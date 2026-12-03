//! Interactive timeline scrubber (ratatui + crossterm).

use std::collections::HashMap;
use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Terminal;

use crate::attribution::agent_color_seed;
use crate::commands;
use crate::error::Result;
use crate::handoff;
use crate::meta::Snapshot;
use crate::shadow_git::ShadowGit;

const AGENT_COLORS: [Color; 6] = [
    Color::Cyan,
    Color::Green,
    Color::Yellow,
    Color::Magenta,
    Color::Blue,
    Color::LightRed,
];

const MAX_DIFF_LINES: usize = 4000;

struct App {
    snaps: Vec<Snapshot>,          // newest first
    view: Vec<usize>,              // indices into snaps after filtering
    sel: usize,
    filter: Option<String>,
    input: String,
    input_active: bool,
    status: String,
    diffs: HashMap<usize, String>, // snap index -> rendered diff (cached)
}

pub fn run(shadow: &ShadowGit) -> Result<()> {
    let mut terminal = ratatui::init();
    let result = run_app(&mut terminal, shadow);
    ratatui::restore();
    result
}

fn run_app(terminal: &mut Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>, shadow: &ShadowGit) -> Result<()> {
    let snaps = shadow.list(1000)?;
    let mut app = App {
        view: (0..snaps.len()).collect(),
        snaps,
        sel: 0,
        filter: None,
        input: String::new(),
        input_active: false,
        status: "j/k scrub · f filter · r rewind · h handoff · q quit".into(),
        diffs: HashMap::new(),
    };
    loop {
        // Cache the diff for the currently selected snapshot (git diff per
        // frame would be far too expensive).
        if let Some(&idx) = app.view.get(app.sel) {
            if !app.diffs.contains_key(&idx) {
                let parent = app.snaps.get(idx + 1).map(|s| s.id.clone());
                let id = app.snaps[idx].id.clone();
                if let Ok(d) = shadow.diff(parent.as_deref(), &id) {
                    app.diffs.insert(idx, cap_diff(&d));
                }
            }
        }
        terminal.draw(|f| draw(f, &app, shadow))?;

        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(key) = event::read()? else { continue };
        if key.kind == KeyEventKind::Release {
            continue;
        }

        if app.input_active {
            match key.code {
                KeyCode::Enter => {
                    let f = app.input.trim().to_lowercase();
                    app.filter = if f.is_empty() { None } else { Some(f) };
                    apply_filter(&mut app);
                    app.input_active = false;
                    app.input.clear();
                    app.sel = 0;
                }
                KeyCode::Esc => {
                    app.input_active = false;
                    app.input.clear();
                }
                KeyCode::Backspace => {
                    app.input.pop();
                }
                KeyCode::Char(c) => app.input.push(c),
                _ => {}
            }
            continue;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => break,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
            KeyCode::Char('j') | KeyCode::Down => app.sel = (app.sel + 1).min(app.view.len().saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => app.sel = app.sel.saturating_sub(1),
            KeyCode::Char('f') => {
                app.input_active = true;
                app.status = "filter: type agent substring, Enter to apply, Esc to cancel".into();
            }
            KeyCode::Char('r') => {
                if let Some(&idx) = app.view.get(app.sel) {
                    let id = app.snaps[idx].id.clone();
                    match commands::rewind_to(shadow, &id) {
                        Ok((_, post, changed)) => {
                            app.status = format!("rewound -> {} ({} files)", &post[..8.min(post.len())], changed.len());
                            reload(shadow, &mut app);
                        }
                        Err(e) => app.status = format!("rewind failed: {e}"),
                    }
                }
            }
            KeyCode::Char('h') => {
                match handoff::build_packet(shadow.repo_root(), shadow, "markdown", false)
                    .and_then(|p| handoff::write_latest(shadow, &p).map(|_| p))
                {
                    Ok(packet) => {
                        let _ = handoff::copy_clipboard(&packet);
                        app.status = "handoff packet -> clipboard + handoff-latest.md".into();
                    }
                    Err(e) => app.status = format!("handoff failed: {e}"),
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn apply_filter(app: &mut App) {
    app.view = app
        .snaps
        .iter()
        .enumerate()
        .filter(|(_, s)| match &app.filter {
            Some(f) => s.meta.agent.to_lowercase().contains(f),
            None => true,
        })
        .map(|(i, _)| i)
        .collect();
    if app.view.is_empty() {
        app.view = (0..app.snaps.len()).collect();
        app.sel = 0;
    }
}

fn reload(shadow: &ShadowGit, app: &mut App) {
    if let Ok(snaps) = shadow.list(1000) {
        app.snaps = snaps;
        app.view = (0..app.snaps.len()).collect();
        app.sel = 0;
        app.diffs.clear();
        apply_filter(app);
    }
}

fn draw(f: &mut ratatui::Frame, app: &App, _shadow: &ShadowGit) {
    let area = f.area();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(area);
    let main_area = rows[0];
    let status_area = rows[1];

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(main_area);

    // ---- left: timeline ---------------------------------------------------
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        format!(" SHADOW TIMELINE ({} snapshots) ", app.snaps.len()),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if let Some(flt) = &app.filter {
        lines.push(Line::from(Span::styled(
            format!(" filter: {flt}  (f to change)"),
            Style::default().fg(Color::DarkGray),
        )));
    }
    for (pos, &idx) in app.view.iter().enumerate() {
        let s = &app.snaps[idx];
        let color = AGENT_COLORS[agent_color_seed(&s.meta.agent) as usize];
        let time = s.meta.ts.get(11..16).unwrap_or("--:--");
        let stats = format!("+{} -{}", s.meta.added, s.meta.deleted);
        let badge = s.meta.test_status.as_deref().unwrap_or("");
        let text = format!(
            " {:>2} {} {:<10} {:<9} {:<5} {}",
            pos + 1,
            time,
            s.meta.agent,
            stats,
            badge,
            s.meta.kind
        );
        let style = if pos == app.sel {
            Style::default().bg(Color::DarkGray).fg(color).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(color)
        };
        lines.push(Line::from(Span::styled(text, style)));
    }
    let left = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(".snapshots"))
        .scroll((app.sel.saturating_sub(10) as u16, 0));
    f.render_widget(left, cols[0]);

    // ---- right: diff -------------------------------------------------------
    let right_lines = selected_diff(app);
    let right = Paragraph::new(right_lines)
        .block(Block::default().borders(Borders::ALL).title("diff preview"))
        .wrap(Wrap { trim: false })
        .scroll((0, 0));
    f.render_widget(right, cols[1]);

    // ---- status bar ---------------------------------------------------------
    let status_text = if app.input_active {
        format!("> {}", app.input)
    } else {
        app.status.clone()
    };
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            status_text,
            Style::default().fg(Color::Yellow),
        ))),
        status_area,
    );
}

fn cap_diff(diff: &str) -> String {
    let lines: Vec<&str> = diff.lines().collect();
    if lines.len() <= MAX_DIFF_LINES {
        return diff.to_string();
    }
    let mut out = lines[..MAX_DIFF_LINES].join("\n");
    out.push_str(&format!("\n... truncated {} lines ...", lines.len() - MAX_DIFF_LINES));
    out
}

fn selected_diff(app: &App) -> Vec<Line<'static>> {
    let Some(&idx) = app.view.get(app.sel) else {
        return vec![Line::from("no snapshots yet — run `kaal watch` first")];
    };
    let snap = &app.snaps[idx];

    let diff = app
        .diffs
        .get(&idx)
        .cloned()
        .unwrap_or_default();

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        format!("{}  agent={}  +{} -{}", snap.id, snap.meta.agent, snap.meta.added, snap.meta.deleted),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    for (i, l) in diff.lines().enumerate() {
        if i >= MAX_DIFF_LINES {
            lines.push(Line::from("... truncated ..."));
            break;
        }
        let style = if l.starts_with("+++") || l.starts_with("---") {
            Style::default().fg(Color::DarkGray)
        } else if l.starts_with('+') {
            Style::default().fg(Color::Green)
        } else if l.starts_with('-') {
            Style::default().fg(Color::Red)
        } else if l.starts_with("@@") {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(l.to_string(), style)));
    }
    lines
}
