use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Gauge, List, ListItem, Paragraph, Row, Table, Wrap,
};
use ratatui::Frame;

use super::app::{
    format_opt_bytes, global_field_value, pair_field_value, App, PairRow, Screen, SnapRow,
    GLOBAL_FIELDS, PAIR_FIELDS,
};
use super::browse::{self, BrowseFilter, EntryKind};
use crate::schedule::describe_schedule;
use crate::version;

// Dark slate theme with high-contrast labels and status colors.
const BG: Color = Color::Rgb(16, 20, 28);
const PANEL: Color = Color::Rgb(22, 28, 40);
const HEADER_BG: Color = Color::Rgb(28, 38, 56);
const SEL_BG: Color = Color::Rgb(36, 92, 140);
const SEL_FG: Color = Color::Rgb(245, 250, 255);
const TEXT: Color = Color::Rgb(226, 232, 240);
const LABEL: Color = Color::Rgb(148, 163, 184);
const TITLE: Color = Color::Rgb(125, 211, 252);
const ACCENT: Color = Color::Rgb(56, 189, 248);
const OK: Color = Color::Rgb(74, 222, 128);
const BAD: Color = Color::Rgb(248, 113, 113);
const WARN: Color = Color::Rgb(250, 204, 21);
const PURPLE: Color = Color::Rgb(196, 181, 253);
const PINK: Color = Color::Rgb(244, 114, 182);
const TEAL: Color = Color::Rgb(45, 212, 191);
const ORANGE: Color = Color::Rgb(251, 146, 60);
const DIM: Color = Color::Rgb(100, 116, 139);
const KEY_BG: Color = Color::Rgb(30, 41, 59);
const RUN_BG: Color = Color::Rgb(153, 27, 27);
const RUN_FG: Color = Color::Rgb(254, 242, 242);

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(BG).fg(TEXT)), area);

    let run_bar = app.any_job_running();
    let mut constraints = vec![Constraint::Length(1)];
    if run_bar {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(5));
    constraints.push(Constraint::Length(2));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    draw_header(frame, chunks[0], app);
    let mut body = 1;
    if run_bar {
        draw_run_bar(frame, chunks[1], app);
        body = 2;
    }
    match app.screen {
        Screen::Home => draw_home(frame, chunks[body], app),
        Screen::Project => draw_project(frame, chunks[body], app),
        Screen::Config => draw_config(frame, chunks[body], app, false),
        Screen::Global => draw_config(frame, chunks[body], app, true),
        Screen::Daemon => draw_daemon(frame, chunks[body], app),
        Screen::Help => draw_help(frame, chunks[body]),
        Screen::Browse => draw_browse(frame, chunks[body], app),
    }
    draw_footer(frame, chunks[body + 1], app);

    if app.job_modal_open() {
        draw_progress(frame, area, app);
    }
    if app.help && app.screen != Screen::Help {
        draw_help_overlay(frame, area);
    }
    if let Some(cmd) = &app.restore_cmd {
        draw_restore(frame, area, cmd);
    }
    if let Some(confirm) = &app.confirm_delete {
        draw_confirm_delete(frame, area, confirm);
    }
    if app.confirm_uninstall {
        draw_confirm_uninstall(frame, area, app);
    }
}

fn panel(title: impl Into<String>, border: Color) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border).bg(PANEL))
        .title(Span::styled(
            title.into(),
            Style::default().fg(TITLE).bg(PANEL).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(PANEL).fg(TEXT))
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let screen = match app.screen {
        Screen::Home => "Home",
        Screen::Project => "Project",
        Screen::Config => "Config",
        Screen::Global => "Settings",
        Screen::Daemon => "Daemon",
        Screen::Help => "Help",
        Screen::Browse => "Snapshot",
    };
    let daemon = if app.daemon_alive {
        Span::styled(
            " daemon on ",
            Style::default().fg(Color::Black).bg(OK).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            " daemon off ",
            Style::default().fg(TEXT).bg(Color::Rgb(51, 65, 85)),
        )
    };
    let job = if app.job_running {
        Span::styled(
            format!(" {} {} ", app.job_kind, app.job_pair_name()),
            Style::default()
                .fg(RUN_FG)
                .bg(RUN_BG)
                .add_modifier(Modifier::BOLD),
        )
    } else if let Some(job) = &app.daemon_job {
        Span::styled(
            format!(" daemon {} {} ", job.kind, job.pair_name),
            Style::default()
                .fg(RUN_FG)
                .bg(RUN_BG)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" idle ", Style::default().fg(TEAL).bg(HEADER_BG))
    };
    let line = Line::from(vec![
        Span::styled(
            format!(" macsync {} ", version()),
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", Style::default().bg(HEADER_BG)),
        Span::styled(
            format!(" {screen} "),
            Style::default()
                .fg(Color::Black)
                .bg(PURPLE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", Style::default().bg(HEADER_BG)),
        daemon,
        Span::styled(" ", Style::default().bg(HEADER_BG)),
        job,
        Span::styled(
            format!("  rsync {} ", app.cfg.rsync_path),
            Style::default().fg(LABEL).bg(HEADER_BG),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(HEADER_BG).fg(TEXT)),
        area,
    );
}

fn draw_run_bar(frame: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![Span::styled(
        " JOB RUNNING ",
        Style::default()
            .fg(RUN_FG)
            .bg(RUN_BG)
            .add_modifier(Modifier::BOLD),
    )];
    if app.job_running {
        let kind = if app.job_kind.is_empty() {
            "job"
        } else {
            app.job_kind.as_str()
        };
        spans.push(Span::styled(
            format!(" {kind}  {} ", app.job_pair_name()),
            Style::default().fg(RUN_FG).bg(RUN_BG),
        ));
        if let Some(p) = &app.backup_progress {
            spans.push(Span::styled(
                format!(" {}%  {} ", p.percent.clamp(0, 100), p.summary_line()),
                Style::default().fg(RUN_FG).bg(RUN_BG),
            ));
        } else if let Some(p) = &app.measure_progress {
            spans.push(Span::styled(
                format!(
                    " measuring {}  {}/{} ",
                    p.snapshot,
                    p.snapshots_done + 1,
                    p.snapshots_total.max(1)
                ),
                Style::default().fg(RUN_FG).bg(RUN_BG),
            ));
        } else if !app.status_line.is_empty() {
            spans.push(Span::styled(
                format!(" {} ", app.status_line),
                Style::default().fg(RUN_FG).bg(RUN_BG),
            ));
        }
        if app.tui_job_view() {
            let view = if app.job_modal_maximized {
                "  J minimize  esc minimize"
            } else {
                "  J maximize"
            };
            spans.push(Span::styled(
                view,
                Style::default().fg(Color::Rgb(254, 202, 202)).bg(RUN_BG),
            ));
        }
        if app.job_kind != "delete" && app.job_kind != "measure" {
            spans.push(Span::styled(
                "  x cancel",
                Style::default().fg(Color::Rgb(254, 202, 202)).bg(RUN_BG),
            ));
        }
    } else if let Some(job) = &app.daemon_job {
        spans.push(Span::styled(
            format!(" daemon {}  {} ", job.kind, job.pair_name),
            Style::default().fg(RUN_FG).bg(RUN_BG),
        ));
        if !job.started.is_empty() {
            spans.push(Span::styled(
                format!(" started {} ", job.started),
                Style::default().fg(Color::Rgb(254, 202, 202)).bg(RUN_BG),
            ));
        }
        if !job.queue.is_empty() {
            spans.push(Span::styled(
                format!(" queued {} ", job.queue.len()),
                Style::default().fg(Color::Rgb(254, 202, 202)).bg(RUN_BG),
            ));
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(RUN_BG).fg(RUN_FG)),
        area,
    );
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let job_view = app.tui_job_view();
    let job_key = if app.job_modal_open() {
        ("J", "minimize")
    } else {
        ("J", "job")
    };
    let keys: Vec<(&str, &str)> = match app.screen {
        Screen::Home => {
            let mut keys = vec![
                ("a", "add"),
                ("c", "edit"),
                ("enter", "open"),
                ("b", "backup"),
                ("B", "all"),
                ("d", "daemon"),
                ("g", "settings"),
            ];
            if job_view {
                keys.push(job_key);
            }
            keys.extend([("?", "help"), ("q", "quit"), ("esc", "quit")]);
            keys
        }
        Screen::Project => {
            let mut keys = vec![
                ("↑↓", "scroll"),
                ("b", "backup"),
                ("i", "integrity"),
                ("m", "measure"),
                ("M", "source size"),
                ("c", "config"),
                ("e", "restore"),
                ("d", "delete"),
                ("x", "cancel"),
            ];
            if job_view {
                keys.push(job_key);
            }
            keys.push(("esc", "back"));
            keys
        }
        Screen::Config => vec![
            ("type", "edit"),
            ("↑↓", "next"),
            ("ctrl-s", "save"),
            ("F2", "save"),
            ("ctrl-x", "remove"),
            ("esc", "back"),
        ],
        Screen::Global => vec![
            ("type", "edit"),
            ("↑↓", "next"),
            ("ctrl-s", "save"),
            ("F2", "save"),
            ("ctrl-t", "test ntfy"),
            ("esc", "back"),
        ],
        Screen::Daemon => {
            let mut keys = vec![("i", "install"), ("u", "uninstall"), ("R", "reload")];
            if job_view {
                keys.push(job_key);
            }
            keys.push(("esc", "back"));
            keys
        }
        Screen::Help => vec![("esc", "back")],
        Screen::Browse => {
            let mut keys = vec![
                ("↑↓", "select"),
                ("enter", "open"),
                ("bksp", "up"),
                ("f", "all/new"),
            ];
            if job_view {
                keys.push(job_key);
            }
            keys.push(("esc", "back"));
            keys
        }
    };
    let mut spans = Vec::new();
    for (i, (key, label)) in keys.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", Style::default().bg(BG)));
        }
        spans.push(Span::styled(
            format!(" {key} "),
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(TEXT).bg(BG),
        ));
    }
    let flash = if app.flash.is_empty() {
        app.status_line.clone()
    } else {
        app.flash.clone()
    };
    let flash_style = if flash.to_lowercase().contains("fail")
        || flash.to_lowercase().contains("error")
        || flash.to_lowercase().contains("cannot")
    {
        Style::default().fg(BAD).bg(BG).add_modifier(Modifier::BOLD)
    } else if flash.is_empty() {
        Style::default().fg(DIM).bg(BG)
    } else {
        Style::default().fg(TEAL).bg(BG)
    };
    let text = vec![Line::from(spans), Line::from(Span::styled(flash, flash_style))];
    frame.render_widget(Paragraph::new(text).style(Style::default().bg(BG)), area);
}

fn draw_home(frame: &mut Frame, area: Rect, app: &mut App) {
    app.home_click_row = area.y.saturating_add(2);
    if app.rows.is_empty() {
        let lines = vec![
            Line::from(Span::styled(
                "No projects yet.",
                Style::default().fg(WARN).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("Press ", Style::default().fg(TEXT)),
                Span::styled(
                    " a ",
                    Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" to add the first project.", Style::default().fg(TEXT)),
            ]),
            Line::from(Span::styled(
                "Fill in name, source, and destination, then Ctrl-S to save.",
                Style::default().fg(LABEL),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "Source can be a local folder or user@host:path.",
                Style::default().fg(TEAL),
            )),
            Line::from(Span::styled(
                "Destination must be an existing local directory.",
                Style::default().fg(ORANGE),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(panel(" Projects ", ACCENT)),
            area,
        );
        return;
    }

    let wide = area.width >= 110;
    let header = if wide {
        Row::new(vec![
            "Name", "Status", "Snaps", "Last backup", "Next", "Free", "Unique",
        ])
    } else {
        Row::new(vec!["Name", "Status", "Snaps", "Last backup"])
    }
    .style(
        Style::default()
            .fg(TITLE)
            .bg(HEADER_BG)
            .add_modifier(Modifier::BOLD),
    )
    .height(1);

    let rows = app.rows.iter().enumerate().map(|(i, r)| {
        let selected = i == app.selected;
        let base = if selected {
            Style::default().fg(SEL_FG).bg(SEL_BG)
        } else {
            Style::default().fg(TEXT).bg(PANEL)
        };
        let status = pair_status(r, app);
        let status_style = if selected {
            base
        } else {
            Style::default()
                .fg(Color::Black)
                .bg(status_color(r, app))
                .add_modifier(Modifier::BOLD)
        };
        let row = if wide {
            Row::new(vec![
                Cell::from(r.name.clone()).style(base.add_modifier(Modifier::BOLD)),
                Cell::from(format!(" {status} ")).style(status_style),
                Cell::from(r.snap_count.to_string()).style(tint(base, selected, PURPLE)),
                Cell::from(r.last_backup.clone().unwrap_or_else(|| "never".into()))
                    .style(tint(base, selected, LABEL)),
                Cell::from(r.next_backup.clone().unwrap_or_else(|| "manual".into()))
                    .style(tint(base, selected, TEAL)),
                Cell::from(format_opt_bytes(r.free_bytes)).style(tint(base, selected, ORANGE)),
                Cell::from(unique_label(r, app)).style(tint(base, selected, PINK)),
            ])
        } else {
            Row::new(vec![
                Cell::from(r.name.clone()).style(base.add_modifier(Modifier::BOLD)),
                Cell::from(format!(" {status} ")).style(status_style),
                Cell::from(r.snap_count.to_string()).style(tint(base, selected, PURPLE)),
                Cell::from(r.last_backup.clone().unwrap_or_else(|| "never".into()))
                    .style(tint(base, selected, LABEL)),
            ])
        };
        row.style(base)
    });

    let widths = if wide {
        vec![
            Constraint::Percentage(18),
            Constraint::Percentage(16),
            Constraint::Length(7),
            Constraint::Percentage(20),
            Constraint::Percentage(16),
            Constraint::Length(10),
            Constraint::Length(15),
        ]
    } else {
        vec![
            Constraint::Percentage(30),
            Constraint::Percentage(25),
            Constraint::Length(7),
            Constraint::Percentage(30),
        ]
    };

    let table = Table::new(rows, widths)
        .header(header.style(Style::default().bg(HEADER_BG)))
        .block(panel(" Projects ", ACCENT))
        .style(Style::default().bg(PANEL).fg(TEXT));
    frame.render_widget(table, area);
}

fn tint(base: Style, selected: bool, color: Color) -> Style {
    if selected {
        base
    } else {
        base.fg(color)
    }
}

fn unique_label(r: &PairRow, app: &App) -> String {
    if app.measuring_pair(&r.id) {
        return "in progress…".into();
    }
    match (r.cached_total, r.cached_partial) {
        (Some(n), true) => format!("{}+", format_opt_bytes(Some(n))),
        (Some(n), false) => format_opt_bytes(Some(n)),
        _ => "—".into(),
    }
}

fn pair_status(r: &PairRow, app: &App) -> String {
    if app.job_running && app.job_pair == r.id {
        return "running".into();
    }
    if let Some(job) = &app.daemon_job {
        if job.pair_id == r.id {
            return format!("daemon {}", job.kind);
        }
    }
    if !r.enabled {
        return "disabled".into();
    }
    if !r.dest_ok {
        return "dest missing".into();
    }
    if r.inprogress {
        return "incomplete".into();
    }
    match r.last_backup_ok {
        Some(false) => "failed".into(),
        Some(true) => "ok".into(),
        None => "never".into(),
    }
}

fn status_color(r: &PairRow, app: &App) -> Color {
    if (app.job_running && app.job_pair == r.id)
        || app
            .daemon_job
            .as_ref()
            .map(|j| j.pair_id == r.id)
            .unwrap_or(false)
    {
        return BAD;
    }
    if !r.enabled {
        return DIM;
    }
    if !r.dest_ok || r.last_backup_ok == Some(false) {
        return BAD;
    }
    if r.inprogress {
        return ORANGE;
    }
    if r.last_backup_ok.is_none() {
        return ACCENT;
    }
    OK
}

fn draw_project(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(row) = app.rows.get(app.selected).cloned() else {
        frame.render_widget(
            Paragraph::new("No project selected").style(Style::default().fg(WARN).bg(PANEL)),
            area,
        );
        return;
    };
    let pair = app.cfg.pair_by_id(&row.id).cloned();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(11),
            Constraint::Percentage(45),
            Constraint::Min(5),
        ])
        .split(area);

    let pst = app.state.pairs.get(&row.id);
    let enabled = pair.as_ref().map(|p| p.enabled).unwrap_or(false);
    let integrity_sched = pair
        .as_ref()
        .map(|p| schedule_display(&p.integrity_schedule))
        .unwrap_or_else(|| "—".into());
    let backup_sched = pair
        .as_ref()
        .map(|p| schedule_display(&p.backup_schedule))
        .unwrap_or_else(|| "—".into());

    let overview = vec![
        Line::from(vec![
            Span::styled(
                format!(" {} ", row.name),
                Style::default()
                    .fg(Color::Black)
                    .bg(ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                if enabled { " enabled " } else { " disabled " },
                Style::default()
                    .fg(Color::Black)
                    .bg(if enabled { OK } else { DIM }),
            ),
        ]),
        Line::from(vec![
            label("source "),
            Span::styled(row.source.clone(), Style::default().fg(TEAL)),
            Span::styled("  →  ", Style::default().fg(DIM)),
            label("dest "),
            Span::styled(row.destination.clone(), Style::default().fg(ORANGE)),
        ]),
        Line::from(vec![
            label("latest "),
            Span::styled(
                row.latest.clone().unwrap_or_else(|| "—".into()),
                Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled(
                if row.dest_ok {
                    " dest ok ".to_string()
                } else {
                    format!(" {} ", row.dest_error)
                },
                Style::default()
                    .fg(Color::Black)
                    .bg(if row.dest_ok { OK } else { BAD }),
            ),
        ]),
        Line::from(vec![
            label("backup "),
            Span::styled(
                row.last_backup.clone().unwrap_or_else(|| "never".into()),
                Style::default().fg(TEXT),
            ),
            Span::raw(" "),
            status_span(row.last_backup_ok),
            Span::raw("    "),
            label("integrity "),
            Span::styled(
                row.last_integrity.clone().unwrap_or_else(|| "never".into()),
                Style::default().fg(TEXT),
            ),
            Span::raw(" "),
            status_span(row.last_integrity_ok),
        ]),
        Line::from(vec![
            label("next "),
            Span::styled(
                row.next_backup.clone().unwrap_or_else(|| "manual".into()),
                Style::default().fg(TEAL),
            ),
            Span::raw("    "),
            label("snaps "),
            Span::styled(row.snap_count.to_string(), Style::default().fg(PURPLE)),
            Span::raw("    "),
            label("free "),
            Span::styled(format_opt_bytes(row.free_bytes), Style::default().fg(ORANGE)),
            Span::raw("    "),
            label("unique "),
            Span::styled(unique_label(&row, app), Style::default().fg(PINK)),
            Span::raw("    "),
            label("source size "),
            Span::styled(format_opt_bytes(row.source_bytes), Style::default().fg(TEAL)),
        ]),
        Line::from(vec![
            label("schedule "),
            Span::styled(backup_sched, Style::default().fg(ACCENT)),
            Span::raw("    "),
            label("check "),
            Span::styled(integrity_sched, Style::default().fg(PURPLE)),
        ]),
        Line::from(Span::styled(
            pst.and_then(|p| p.last_backup_summary.clone())
                .unwrap_or_default(),
            Style::default().fg(LABEL),
        )),
    ];
    frame.render_widget(
        Paragraph::new(overview)
            .wrap(Wrap { trim: true })
            .block(panel(" Overview ", ACCENT)),
        chunks[0],
    );

    let measuring = app
        .selected_pair()
        .map(|p| app.measuring_pair(&p.id))
        .unwrap_or(false);
    let snap_rows = app
        .snaps
        .iter()
        .enumerate()
        .map(|(i, s)| snap_row(i, s, app.snap_selected, measuring));
    let selected_label = if app.snaps.is_empty() {
        " Snapshots  (unique size after Measure) ".to_string()
    } else if measuring {
        format!(
            " Snapshots  {}/{}  measuring unique sizes… ",
            app.snap_selected + 1,
            app.snaps.len()
        )
    } else {
        format!(
            " Snapshots  {}/{}  (↑↓ scroll) ",
            app.snap_selected + 1,
            app.snaps.len()
        )
    };
    let table = Table::new(
        snap_rows,
        [
            Constraint::Length(20),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Length(15),
            Constraint::Length(10),
        ],
    )
    .header(
        Row::new(vec!["Snapshot", "", "Retain", "Unique", "Files"])
            .style(
                Style::default()
                    .fg(TITLE)
                    .bg(HEADER_BG)
                    .add_modifier(Modifier::BOLD),
            ),
    )
    .block(panel(selected_label, PURPLE))
    .row_highlight_style(Style::default().fg(SEL_FG).bg(SEL_BG))
    .style(Style::default().bg(PANEL).fg(TEXT));
    if app.snaps.is_empty() {
        app.snap_table.select(None);
    } else {
        app.snap_table.select(Some(app.snap_selected));
    }
    frame.render_stateful_widget(table, chunks[1], &mut app.snap_table);
    app.snap_click_row = chunks[1].y.saturating_add(2);

    if app.tui_job_view() && !app.job_modal_maximized {
        draw_job_panel(frame, chunks[2], app);
    } else {
        let log_height = chunks[2].height.saturating_sub(2) as usize;
        let log_lines = color_log(&app.log_tail, log_height);
        frame.render_widget(
            Paragraph::new(log_lines)
                .wrap(Wrap { trim: false })
                .block(panel(" Log ", TEAL)),
            chunks[2],
        );
    }
}

fn draw_browse(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(state) = app.browse.as_mut() else {
        frame.render_widget(Paragraph::new("No snapshot open"), area);
        return;
    };
    let filter = match state.filter {
        BrowseFilter::All => "all files",
        BrowseFilter::Modified => "new files only",
    };
    let path = if state.rel.as_os_str().is_empty() {
        "/".to_string()
    } else {
        format!("/{}", state.rel.display())
    };
    let status = if let Some(err) = &state.error {
        err.clone()
    } else if state.loading {
        "listing…".into()
    } else if state.sizing {
        format!("sizing folders… {} files", state.files_seen)
    } else {
        "ready".into()
    };
    let title = format!(
        " {}  {}  {}  {} ",
        state.snapshot, path, filter, status
    );
    let visible = browse::visible_entries(&state.entries, state.filter);
    if state.selected >= visible.len() {
        state.selected = visible.len().saturating_sub(1);
    }
    let rows = visible.iter().enumerate().map(|(vis_i, idx)| {
        let entry = &state.entries[*idx];
        let selected = vis_i == state.selected;
        let base = if selected {
            Style::default().fg(SEL_FG).bg(SEL_BG)
        } else {
            Style::default().fg(entry_color(entry)).bg(PANEL)
        };
        let name = if entry.is_dir {
            format!("{}/", entry.name)
        } else {
            entry.name.clone()
        };
        let kind = match entry.kind {
            EntryKind::Linked => "link",
            EntryKind::New => "new",
            EntryKind::Mixed => "changed",
        };
        Row::new(vec![
            Cell::from(name).style(base.add_modifier(Modifier::BOLD)),
            Cell::from(kind).style(base),
            Cell::from(size_label(entry.full_bytes)).style(base),
            Cell::from(size_label(entry.new_bytes)).style(base),
        ])
        .style(base)
    });
    let table = Table::new(
        rows,
        [
            Constraint::Percentage(55),
            Constraint::Length(10),
            Constraint::Length(12),
            Constraint::Length(12),
        ],
    )
    .header(
        Row::new(vec!["Name", "Kind", "Full", "New"]).style(
            Style::default()
                .fg(TITLE)
                .bg(HEADER_BG)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(panel(title, PINK))
    .style(Style::default().bg(PANEL).fg(TEXT));
    if visible.is_empty() {
        state.table.select(None);
    } else {
        state.table.select(Some(state.selected));
    }
    frame.render_stateful_widget(table, area, &mut state.table);
    state.click_row = area.y.saturating_add(2);
}

fn entry_color(entry: &browse::BrowseEntry) -> Color {
    match entry.kind {
        EntryKind::New => PINK,
        EntryKind::Mixed => WARN,
        EntryKind::Linked => TEAL,
    }
}

fn size_label(v: Option<u64>) -> String {
    v.map(crate::rsync::format_bytes)
        .unwrap_or_else(|| "…".into())
}

fn snap_row(i: usize, s: &SnapRow, selected: usize, measuring: bool) -> Row<'static> {
    let sel = i == selected;
    let base = if sel {
        Style::default().fg(SEL_FG).bg(SEL_BG)
    } else {
        Style::default().fg(TEXT).bg(PANEL)
    };
    let retain_style = if sel {
        base
    } else if s.keep {
        Style::default().fg(OK).bg(PANEL)
    } else {
        Style::default().fg(WARN).bg(PANEL).add_modifier(Modifier::BOLD)
    };
    let size = if measuring {
        "in progress…".into()
    } else {
        s.unique_bytes
            .map(|n| format_opt_bytes(Some(n)))
            .unwrap_or_else(|| "—".into())
    };
    Row::new(vec![
        Cell::from(s.name.clone()).style(base.add_modifier(Modifier::BOLD)),
        Cell::from(if s.is_latest { "latest" } else { "" }).style(if sel {
            base
        } else {
            Style::default().fg(ACCENT).bg(PANEL).add_modifier(Modifier::BOLD)
        }),
        Cell::from(if s.keep { "keep" } else { "prune" }).style(retain_style),
        Cell::from(size).style(tint(base, sel, PINK)),
        Cell::from(s.files.map(|n| n.to_string()).unwrap_or_else(|| "—".into()))
            .style(tint(base, sel, LABEL)),
    ])
    .style(base)
}

fn queue_item_name(item: &super::worker::QueueItem) -> &str {
    if item.pair_name.is_empty() {
        item.pair_id.as_str()
    } else {
        item.pair_name.as_str()
    }
}

fn label(text: &str) -> Span<'static> {
    Span::styled(text.to_string(), Style::default().fg(LABEL))
}

fn status_span(v: Option<bool>) -> Span<'static> {
    match v {
        Some(true) => Span::styled(
            " ok ",
            Style::default().fg(Color::Black).bg(OK).add_modifier(Modifier::BOLD),
        ),
        Some(false) => Span::styled(
            " fail ",
            Style::default()
                .fg(Color::Black)
                .bg(BAD)
                .add_modifier(Modifier::BOLD),
        ),
        None => Span::styled(" — ", Style::default().fg(DIM)),
    }
}

fn color_log(tail: &str, max_lines: usize) -> Vec<Line<'static>> {
    let lines: Vec<&str> = tail.lines().collect();
    let keep = max_lines.max(1);
    let start = lines.len().saturating_sub(keep);
    lines[start..]
        .iter()
        .map(|line| {
            let style = if line.contains("[ERROR]") {
                Style::default().fg(BAD)
            } else if line.contains("[WARN]") {
                Style::default().fg(WARN)
            } else if line.contains("progress:") {
                Style::default().fg(TEAL)
            } else if line.contains("[INFO]") {
                Style::default().fg(TEXT)
            } else {
                Style::default().fg(TEXT)
            };
            Line::from(Span::styled((*line).to_string(), style))
        })
        .collect()
}

fn draw_config(frame: &mut Frame, area: Rect, app: &App, global: bool) {
    let fields: &[&str] = if global { GLOBAL_FIELDS } else { PAIR_FIELDS };
    let items: Vec<ListItem> = fields
        .iter()
        .enumerate()
        .map(|(i, field)| {
            let raw = if app.editing && i == app.edit_field {
                app.edit_buffer.clone()
            } else if global {
                global_field_value(&app.cfg, field)
            } else if let Some(pair) = app.selected_pair() {
                pair_field_value(pair, field)
            } else {
                String::new()
            };
            let value = if app.editing && i == app.edit_field {
                format!("{raw}▏")
            } else {
                raw.clone()
            };
            let selected = i == app.edit_field;
            let label_style = if selected {
                Style::default()
                    .fg(SEL_FG)
                    .bg(SEL_BG)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(LABEL).bg(PANEL)
            };
            let value_style = if selected {
                Style::default()
                    .fg(Color::Rgb(255, 255, 255))
                    .bg(SEL_BG)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(field_color(field)).bg(PANEL)
            };
            let mut spans = vec![
                Span::styled(format!(" {field:<22}"), label_style),
                Span::styled(format!(" {value}"), value_style),
            ];
            if *field == "backup_schedule" || *field == "integrity_schedule" {
                let english = describe_schedule(&raw);
                let english_style = if selected {
                    Style::default().fg(SEL_FG).bg(SEL_BG)
                } else {
                    Style::default().fg(LABEL).bg(PANEL)
                };
                spans.push(Span::styled(format!("  {english}"), english_style));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let title = if global {
        " Global settings "
    } else {
        " Project config "
    };
    frame.render_widget(
        List::new(items)
            .block(panel(title, ORANGE))
            .style(Style::default().bg(PANEL).fg(TEXT)),
        area,
    );
}

fn schedule_display(expr: &str) -> String {
    if expr.trim().is_empty() {
        "manual".into()
    } else {
        format!("{expr} ({})", describe_schedule(expr))
    }
}

fn field_color(field: &str) -> Color {
    match field {
        "name" => ACCENT,
        "source" => TEAL,
        "destination" => ORANGE,
        "enabled" | "read_only" => OK,
        "backup_schedule" | "integrity_schedule" => PURPLE,
        "excludes" => PINK,
        s if s.starts_with("keep_") => WARN,
        "rsync_path" | "remote_rsync_path" => TEAL,
        s if s.starts_with("ssh.") => ACCENT,
        s if s.starts_with("notify.") => PINK,
        _ => TEXT,
    }
}

fn draw_daemon(frame: &mut Frame, area: Rect, app: &App) {
    let daemon_line = match (app.daemon_pid, app.daemon_alive) {
        (Some(pid), true) => Line::from(vec![
            label("Daemon  "),
            Span::styled(
                format!(" running pid {pid} "),
                Style::default().fg(Color::Black).bg(OK).add_modifier(Modifier::BOLD),
            ),
        ]),
        (Some(pid), false) => Line::from(vec![
            label("Daemon  "),
            Span::styled(
                format!(" pid {pid} is gone "),
                Style::default().fg(Color::Black).bg(BAD),
            ),
        ]),
        _ => Line::from(vec![
            label("Daemon  "),
            Span::styled(" not running ", Style::default().fg(TEXT).bg(KEY_BG)),
        ]),
    };
    let service_line = if app.service_installed {
        Line::from(vec![
            label("Service  "),
            Span::styled(
                format!(" installed ({}) ", app.service_backend),
                Style::default().fg(Color::Black).bg(OK).add_modifier(Modifier::BOLD),
            ),
        ])
    } else {
        Line::from(vec![
            label("Service  "),
            Span::styled(
                format!(" not installed ({}) ", app.service_backend),
                Style::default().fg(TEXT).bg(KEY_BG),
            ),
        ])
    };
    let mut lines = vec![
        daemon_line,
        service_line,
        Line::from(vec![
            label("Unit     "),
            Span::styled(app.service_path.clone(), Style::default().fg(LABEL)),
        ]),
        Line::from(vec![
            label("Last tick  "),
            Span::styled(
                app.state
                    .last_scheduler_tick
                    .clone()
                    .unwrap_or_else(|| "—".into()),
                Style::default().fg(TEAL),
            ),
        ]),
    ];
    if let Some(job) = &app.daemon_job {
        lines.push(Line::from(vec![
            label("Current job  "),
            Span::styled(
                format!("{} {} ", job.kind, job.pair_name),
                Style::default().fg(WARN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("started {}", job.started), Style::default().fg(LABEL)),
        ]));
        if !job.queue.is_empty() {
            lines.push(Line::from(vec![
                label("Job queue  "),
                Span::styled(job.queue.join(", "), Style::default().fg(PURPLE)),
            ]));
        }
    } else {
        lines.push(Line::from(vec![
            label("Current job  "),
            Span::styled("none", Style::default().fg(DIM)),
        ]));
    }
    if let Some(run) = &app.queue_running {
        lines.push(Line::from(vec![
            label("TUI running  "),
            Span::styled(
                format!("{} {} {}", run.kind, queue_item_name(run), run.status),
                Style::default().fg(WARN),
            ),
        ]));
    }
    for item in &app.queue_waiting {
        lines.push(Line::from(vec![
            label("TUI queued  "),
            Span::styled(
                format!("{} {}", item.kind, queue_item_name(item)),
                Style::default().fg(PURPLE),
            ),
        ]));
    }
    if app.config_dirty_reload {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Config saved. Reload the daemon to apply schedules:",
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(Span::styled(
            "  press R to SIGHUP the daemon pid",
            Style::default().fg(TEAL),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "i install and start the user service    u uninstall    R reload config",
        Style::default().fg(LABEL),
    )));
    lines.push(Line::from(""));
    for row in &app.rows {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:<16}", row.name),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            label(" backup "),
            Span::styled(
                row.last_backup.clone().unwrap_or_else(|| "never".into()),
                Style::default().fg(TEXT),
            ),
            Span::raw(" "),
            status_span(row.last_backup_ok),
            label("  integrity "),
            Span::styled(
                row.last_integrity.clone().unwrap_or_else(|| "never".into()),
                Style::default().fg(TEXT),
            ),
            Span::raw(" "),
            status_span(row.last_integrity_ok),
        ]));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(panel(" Daemon ", TEAL)),
        area,
    );
}

fn draw_help(frame: &mut Frame, area: Rect) {
    frame.render_widget(
        Paragraph::new(help_lines())
            .wrap(Wrap { trim: false })
            .block(panel(" Help ", PURPLE)),
        area,
    );
}

fn draw_help_overlay(frame: &mut Frame, area: Rect) {
    let popup = centered(area, 72, 34);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(help_lines())
            .wrap(Wrap { trim: false })
            .block(panel(" Help ", PURPLE)),
        popup,
    );
}

fn help_lines() -> Vec<Line<'static>> {
    vec![
        help_head("Home"),
        help_item("a", "add project"),
        help_item("c", "edit selected"),
        help_item("enter", "open project"),
        help_item("b / B", "backup one / all enabled"),
        help_item("d / g", "daemon view / settings"),
        Line::from(""),
        help_head("Daemon"),
        help_item("i", "install and start the user service"),
        help_item("u", "uninstall the user service"),
        help_item("R", "reload daemon config"),
        Line::from(""),
        help_head("Project"),
        help_item("↑↓", "scroll snapshots"),
        help_item("enter", "browse snapshot files"),
        help_item("b / i / m / M", "backup / integrity / measure sizes / source size"),
        help_item("c / e", "config / restore command"),
        help_item("d", "delete selected snapshot"),
        help_item("J", "maximize or minimize the job view"),
        help_item("esc", "minimize the job view, or go back"),
        Line::from(""),
        help_head("Snapshot browser"),
        help_item("enter", "open folder"),
        help_item("bksp", "parent folder"),
        help_item("f", "all files / new files only"),
        help_item("colors", "teal link, pink new, yellow changed folder"),
        Line::from(""),
        help_head("Config"),
        help_item("type", "edit the selected field"),
        help_item("↑↓ enter", "move to the next field"),
        help_item("ctrl-s / F2", "save"),
        help_item("ctrl-t", "send a test ntfy notification (settings)"),
        Line::from(""),
        Line::from(Span::styled(
            "A successful backup measures the new snapshot. m fills any missing sizes.",
            Style::default().fg(LABEL),
        )),
        Line::from(Span::styled(
            "M measures a local source folder. Snapshot Measure does not walk the source.",
            Style::default().fg(LABEL),
        )),
        Line::from(Span::styled(
            "Each finished snapshot is saved. Cancel keeps those sizes.",
            Style::default().fg(LABEL),
        )),
        Line::from(Span::styled(
            "Cached sizes persist. Snapshots stay immutable after a backup.",
            Style::default().fg(LABEL),
        )),
    ]
}

fn help_head(text: &str) -> Line<'static> {
    Line::from(Span::styled(
        text.to_string(),
        Style::default().fg(TITLE).add_modifier(Modifier::BOLD),
    ))
}

fn help_item(key: &str, desc: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("  {key:<12}"),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(desc.to_string(), Style::default().fg(TEXT)),
    ])
}

fn draw_job_panel(frame: &mut Frame, area: Rect, app: &App) {
    let title = format!(
        " Job  {}  {}  (J maximize) ",
        if app.job_kind.is_empty() {
            "job"
        } else {
            app.job_kind.as_str()
        },
        app.job_pair_name()
    );
    let block = panel(title, BAD);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let show_gauge = inner.height >= 3;
    let chunks = if show_gauge {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(inner)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(0)])
            .split(inner)
    };
    frame.render_widget(
        Paragraph::new(Line::from(job_header_spans(app)))
            .style(Style::default().bg(PANEL).fg(TEXT)),
        chunks[0],
    );
    let log_area = if show_gauge {
        let pct = app
            .backup_progress
            .as_ref()
            .map(|p| p.percent.clamp(0, 100) as u16)
            .unwrap_or(0);
        frame.render_widget(
            Gauge::default()
                .percent(pct)
                .label(Span::styled(
                    format!("{pct}%"),
                    Style::default().fg(Color::Black).add_modifier(Modifier::BOLD),
                ))
                .gauge_style(Style::default().fg(ACCENT).bg(KEY_BG)),
            chunks[1],
        );
        chunks[2]
    } else if chunks.len() > 1 {
        chunks[1]
    } else {
        return;
    };
    let log_height = log_area.height as usize;
    let log_lines = color_log(&app.job_log, log_height);
    frame.render_widget(
        Paragraph::new(log_lines).style(Style::default().bg(PANEL).fg(TEXT)),
        log_area,
    );
}

fn job_header_spans(app: &App) -> Vec<Span<'static>> {
    let mut header = vec![
        Span::styled(
            format!(" {} ", app.job_kind),
            Style::default()
                .fg(RUN_FG)
                .bg(RUN_BG)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(app.job_pair_name(), Style::default().fg(ACCENT)),
    ];
    if let Some(p) = &app.backup_progress {
        header.push(Span::raw("  "));
        header.push(Span::styled(p.summary_line(), Style::default().fg(TEAL)));
    }
    if let Some(p) = &app.measure_progress {
        header.push(Span::raw("  "));
        header.push(Span::styled(
            format!(
                "measuring {}  files {}  ({}/{})",
                p.snapshot,
                p.files_visited,
                p.snapshots_done + 1,
                p.snapshots_total.max(1)
            ),
            Style::default().fg(PINK),
        ));
    }
    if let Some(run) = &app.queue_running {
        header.push(Span::styled(
            format!("  running {} {}", run.kind, queue_item_name(run)),
            Style::default().fg(WARN),
        ));
    }
    if !app.queue_waiting.is_empty() {
        header.push(Span::styled(
            format!("  queued {}", app.queue_waiting.len()),
            Style::default().fg(PURPLE),
        ));
    }
    if app.job_kind != "delete" {
        header.push(Span::styled("   x cancel", Style::default().fg(LABEL)));
    }
    header
}

fn draw_progress(frame: &mut Frame, area: Rect, app: &App) {
    // Leave the header, red run bar, and footer visible around the overlay.
    let top = 1 + u16::from(app.any_job_running());
    let bottom = 2;
    let popup = Rect {
        x: area.x,
        y: area.y.saturating_add(top),
        width: area.width.max(20),
        height: area.height.saturating_sub(top + bottom).max(8),
    };
    frame.render_widget(Clear, popup);

    let mut header = job_header_spans(app);
    header.push(Span::styled("   J minimize", Style::default().fg(LABEL)));

    let block = panel(" Job ", BAD);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(3),
        ])
        .split(inner);
    frame.render_widget(
        Paragraph::new(Line::from(header)).style(Style::default().bg(PANEL).fg(TEXT)),
        chunks[0],
    );
    let pct = app
        .backup_progress
        .as_ref()
        .map(|p| p.percent.clamp(0, 100) as u16)
        .unwrap_or(0);
    frame.render_widget(
        Gauge::default()
            .percent(pct)
            .label(Span::styled(
                format!("{pct}%"),
                Style::default().fg(Color::Black).add_modifier(Modifier::BOLD),
            ))
            .gauge_style(Style::default().fg(ACCENT).bg(KEY_BG)),
        chunks[1],
    );
    let log_height = chunks[2].height as usize;
    let log_lines = color_log(&app.job_log, log_height);
    frame.render_widget(
        Paragraph::new(log_lines).style(Style::default().bg(PANEL).fg(TEXT)),
        chunks[2],
    );
}

fn draw_confirm_delete(frame: &mut Frame, area: Rect, confirm: &super::app::ConfirmDelete) {
    let popup = centered(area, 70, 10);
    frame.render_widget(Clear, popup);
    let mut lines = vec![
        Line::from(Span::styled(
            format!("Delete snapshot {}?", confirm.snapshot),
            Style::default().fg(BAD).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "This removes the snapshot directory from disk.",
            Style::default().fg(TEXT),
        )),
    ];
    if confirm.is_latest {
        let latest_line = match &confirm.previous {
            Some(prev) => format!("It is latest. latest will point at {prev}."),
            None => "It is the last snapshot. latest will be removed.".into(),
        };
        lines.push(Line::from(Span::styled(latest_line, Style::default().fg(WARN))));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(" y / enter ", Style::default().fg(Color::Black).bg(BAD).add_modifier(Modifier::BOLD)),
        Span::styled(" delete    ", Style::default().fg(TEXT)),
        Span::styled(" esc / n ", Style::default().fg(Color::Black).bg(DIM).add_modifier(Modifier::BOLD)),
        Span::styled(" cancel", Style::default().fg(TEXT)),
    ]));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(panel(" Delete snapshot ", BAD)),
        popup,
    );
}

fn draw_confirm_uninstall(frame: &mut Frame, area: Rect, app: &App) {
    let popup = centered(area, 70, 10);
    frame.render_widget(Clear, popup);
    let lines = vec![
        Line::from(Span::styled(
            "Uninstall the daemon service?",
            Style::default().fg(BAD).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            format!(
                "This stops the scheduler and removes the {} unit.",
                app.service_backend
            ),
            Style::default().fg(TEXT),
        )),
        Line::from(Span::styled(
            app.service_path.clone(),
            Style::default().fg(LABEL),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                " y / enter ",
                Style::default()
                    .fg(Color::Black)
                    .bg(BAD)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" uninstall    ", Style::default().fg(TEXT)),
            Span::styled(
                " esc / n ",
                Style::default()
                    .fg(Color::Black)
                    .bg(DIM)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" cancel", Style::default().fg(TEXT)),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(panel(" Uninstall daemon ", BAD)),
        popup,
    );
}

fn draw_restore(frame: &mut Frame, area: Rect, cmd: &str) {
    let popup = centered(area, 80, 8);
    frame.render_widget(Clear, popup);
    let lines = vec![
        Line::from(Span::styled(
            "Restore command, copied if a clipboard tool is available:",
            Style::default().fg(LABEL),
        )),
        Line::from(""),
        Line::from(Span::styled(
            cmd.to_string(),
            Style::default().fg(TEAL).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled("esc close", Style::default().fg(DIM))),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(panel(" Restore ", TEAL)),
        popup,
    );
}

fn centered(area: Rect, width_pct: u16, height: u16) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Fill(1),
            Constraint::Length(height),
            Constraint::Fill(1),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - width_pct) / 2),
            Constraint::Percentage(width_pct),
            Constraint::Percentage((100 - width_pct) / 2),
        ])
        .split(vertical[1])[1]
}
