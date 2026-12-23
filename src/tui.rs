//! Interactive terminal UI for Faultline powered by `ratatui` and `crossterm`.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, List, ListItem, Paragraph, Row, Table, TableState};
use ratatui::{Frame, Terminal};
use tokio::sync::mpsc;

/// Maximum number of log entries retained in the live request log ring buffer.
pub const MAX_LOG_ENTRIES: usize = 500;

/// A single rule displayed in the TUI rules table.
#[derive(Debug, Clone, PartialEq)]
pub struct TuiRuleRow {
    pub name: String,
    pub method: Option<String>,
    pub path_pattern: String,
    pub probability: f64,
    pub action_summary: String,
    pub enabled: bool,
}

/// A single request/fault event displayed in the live request log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiLogEntry {
    pub timestamp: String,
    pub method: String,
    pub path: String,
    pub tag: String,
    pub status: String,
    pub detail: String,
}

/// Static proxy metadata displayed in the TUI header bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiHeaderInfo {
    pub version: String,
    pub seed: u64,
    pub listen: String,
    pub upstream: String,
    pub metrics_url: Option<String>,
    pub control_url: Option<String>,
    pub watching: bool,
}

/// Updates pushed from the proxy/watcher into the TUI loop.
#[derive(Debug, Clone, PartialEq)]
pub enum TuiUpdate {
    Log(TuiLogEntry),
    RulesRefreshed(Vec<TuiRuleRow>),
    StatusBanner(String),
}

/// Commands emitted by user interactions inside the TUI loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiCommand {
    ToggleRule(usize),
    EnableAll,
    DisableAll,
    Quit,
}

/// In-memory state rendered by [`render_ui`].
#[derive(Debug, Clone)]
pub struct TuiState {
    pub header: TuiHeaderInfo,
    pub rules: Vec<TuiRuleRow>,
    pub selected_rule: usize,
    pub logs: VecDeque<TuiLogEntry>,
    pub total_requests: u64,
    pub total_faults: u64,
    pub status_banner: Option<String>,
}

impl TuiState {
    /// Creates a new TUI state with empty logs and zeroed counters.
    pub fn new(header: TuiHeaderInfo, rules: Vec<TuiRuleRow>) -> Self {
        Self {
            header,
            rules,
            selected_rule: 0,
            logs: VecDeque::new(),
            total_requests: 0,
            total_faults: 0,
            status_banner: None,
        }
    }

    /// Applies an incoming [`TuiUpdate`], maintaining ring buffer bounds and counters.
    pub fn apply_update(&mut self, update: TuiUpdate) {
        match update {
            TuiUpdate::Log(entry) => {
                self.total_requests = self.total_requests.saturating_add(1);
                if !is_pass_tag(&entry.tag) {
                    self.total_faults = self.total_faults.saturating_add(1);
                }
                while self.logs.len() >= MAX_LOG_ENTRIES {
                    self.logs.pop_front();
                }
                self.logs.push_back(entry);
            }
            TuiUpdate::RulesRefreshed(rules) => {
                self.rules = rules;
                self.clamp_selection();
            }
            TuiUpdate::StatusBanner(banner) => {
                self.status_banner = Some(banner);
            }
        }
    }

    fn clamp_selection(&mut self) {
        if self.rules.is_empty() {
            self.selected_rule = 0;
        } else {
            self.selected_rule = self.selected_rule.min(self.rules.len() - 1);
        }
    }
}

/// Pure keyboard event handler mapping key presses to state updates and optional commands.
pub fn handle_key_event(
    state: &mut TuiState,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> Option<TuiCommand> {
    if modifiers.contains(KeyModifiers::CONTROL) {
        return match code {
            KeyCode::Char('c') | KeyCode::Char('C') => Some(TuiCommand::Quit),
            _ => None,
        };
    }

    match code {
        KeyCode::Char('q') => Some(TuiCommand::Quit),
        KeyCode::Up | KeyCode::Char('k') => {
            if !state.rules.is_empty() {
                state.selected_rule = state.selected_rule.saturating_sub(1);
            }
            None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if !state.rules.is_empty() {
                state.selected_rule = (state.selected_rule + 1).min(state.rules.len() - 1);
            }
            None
        }
        KeyCode::Char(' ') | KeyCode::Enter => {
            if let Some(rule) = state.rules.get_mut(state.selected_rule) {
                rule.enabled = !rule.enabled;
                Some(TuiCommand::ToggleRule(state.selected_rule))
            } else {
                None
            }
        }
        KeyCode::Char('a') => {
            for rule in &mut state.rules {
                rule.enabled = true;
            }
            Some(TuiCommand::EnableAll)
        }
        KeyCode::Char('n') => {
            for rule in &mut state.rules {
                rule.enabled = false;
            }
            Some(TuiCommand::DisableAll)
        }
        _ => None,
    }
}

/// Renders the full Faultline terminal UI for the current [`TuiState`].
pub fn render_ui(frame: &mut Frame, state: &TuiState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Min(5),
            Constraint::Length(4),
        ])
        .split(frame.area());

    render_header(frame, chunks[0], state);

    let middle = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(chunks[1]);

    render_rules_table(frame, middle[0], state);
    render_log_panel(frame, middle[1], state);
    render_footer(frame, chunks[2], state);
}

fn render_header(frame: &mut Frame, area: Rect, state: &TuiState) {
    let h = &state.header;
    let watch_span = if h.watching {
        Span::styled(
            " [WATCH] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            " [STATIC] ",
            Style::default().fg(Color::Gray).bg(Color::DarkGray),
        )
    };

    let line1 = Line::from(vec![
        Span::styled(
            format!("Faultline v{}", h.version),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled("seed:", Style::default().fg(Color::DarkGray)),
        Span::styled(h.seed.to_string(), Style::default().fg(Color::Yellow)),
        Span::raw("  "),
        Span::raw(format!("{} -> {}", h.listen, h.upstream)),
        Span::raw("  "),
        watch_span,
    ]);

    let metrics_text = h.metrics_url.as_deref().unwrap_or("off");
    let control_text = h.control_url.as_deref().unwrap_or("off");
    let fault_pct = if state.total_requests == 0 {
        0.0
    } else {
        (state.total_faults as f64 / state.total_requests as f64) * 100.0
    };

    let line2 = Line::from(vec![
        Span::styled("metrics: ", Style::default().fg(Color::DarkGray)),
        Span::raw(metrics_text),
        Span::styled("  |  ", Style::default().fg(Color::DarkGray)),
        Span::styled("control: ", Style::default().fg(Color::DarkGray)),
        Span::raw(control_text),
        Span::styled("  |  ", Style::default().fg(Color::DarkGray)),
        Span::styled("requests: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            state.total_requests.to_string(),
            Style::default().fg(Color::White),
        ),
        Span::raw("  "),
        Span::styled("faults: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            state.total_faults.to_string(),
            Style::default().fg(if state.total_faults > 0 {
                Color::Red
            } else {
                Color::Green
            }),
        ),
        Span::styled(
            format!(" ({fault_pct:.1}%)"),
            Style::default().fg(Color::DarkGray),
        ),
    ]);

    let block = Block::default().borders(Borders::ALL).title(" Faultline ");
    let paragraph = Paragraph::new(vec![line1, line2]).block(block);
    frame.render_widget(paragraph, area);
}

fn render_rules_table(frame: &mut Frame, area: Rect, state: &TuiState) {
    let enabled_count = state.rules.iter().filter(|r| r.enabled).count();
    let title = format!(" Rules ({enabled_count}/{}) ", state.rules.len());
    let block = Block::default().borders(Borders::ALL).title(title);

    if state.rules.is_empty() {
        let empty = Paragraph::new(Span::styled(
            "No rules configured (all traffic passes through).",
            Style::default().fg(Color::DarkGray),
        ))
        .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let header = Row::new([
        Cell::from("On"),
        Cell::from("Rule"),
        Cell::from("Match"),
        Cell::from("Prob"),
        Cell::from("Action"),
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );

    let rows = state.rules.iter().map(|rule| {
        let toggle = if rule.enabled { "[x]" } else { "[ ]" };
        let toggle_style = if rule.enabled {
            Style::default().fg(Color::Green)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let row_style = if rule.enabled {
            Style::default().fg(Color::White)
        } else {
            Style::default().fg(Color::DarkGray)
        };

        let matcher = match rule.method.as_deref() {
            Some(method) if !method.is_empty() => format!("{method} {}", rule.path_pattern),
            _ => format!("* {}", rule.path_pattern),
        };

        Row::new([
            Cell::from(toggle).style(toggle_style),
            Cell::from(rule.name.as_str()),
            Cell::from(matcher),
            Cell::from(format_probability(rule.probability)),
            Cell::from(rule.action_summary.as_str()),
        ])
        .style(row_style)
    });

    let widths = [
        Constraint::Length(3),
        Constraint::Percentage(24),
        Constraint::Percentage(34),
        Constraint::Length(6),
        Constraint::Min(10),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");

    let mut table_state = TableState::default();
    table_state.select(Some(
        state.selected_rule.min(state.rules.len().saturating_sub(1)),
    ));
    frame.render_stateful_widget(table, area, &mut table_state);
}

fn render_log_panel(frame: &mut Frame, area: Rect, state: &TuiState) {
    let title = format!(
        " Live Request Log ({}/{MAX_LOG_ENTRIES}) ",
        state.logs.len()
    );
    let block = Block::default().borders(Borders::ALL).title(title);

    if state.logs.is_empty() {
        let empty = Paragraph::new(Span::styled(
            "Waiting for requests...",
            Style::default().fg(Color::DarkGray),
        ))
        .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let visible_rows = area.height.saturating_sub(2) as usize;
    let skip = state.logs.len().saturating_sub(visible_rows);

    let items: Vec<ListItem<'_>> = state
        .logs
        .iter()
        .skip(skip)
        .map(|entry| {
            let tag_key = normalize_tag(&entry.tag);
            let tag_color = tag_color(tag_key);
            let status_color = status_color(&entry.status);

            let mut spans = vec![
                Span::styled(
                    format!("{} ", entry.timestamp),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("[{tag_key}] "),
                    Style::default().fg(tag_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{} ", entry.method),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(
                    format!("{} ", entry.path),
                    Style::default().fg(Color::White),
                ),
                Span::styled(entry.status.as_str(), Style::default().fg(status_color)),
            ];

            if !entry.detail.is_empty() {
                spans.push(Span::styled(
                    format!(" {}", entry.detail),
                    Style::default().fg(Color::DarkGray),
                ));
            }

            ListItem::new(Line::from(spans))
        })
        .collect();

    let list = List::new(items).block(block);
    frame.render_widget(list, area);
}

fn render_footer(frame: &mut Frame, area: Rect, state: &TuiState) {
    let hints = Line::from(vec![
        Span::styled(
            "Up/Down/j/k",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(": navigate  "),
        Span::styled(
            "Space/Enter",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(": toggle  "),
        Span::styled(
            "a",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(": enable all  "),
        Span::styled(
            "n",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(": disable all  "),
        Span::styled(
            "q/Ctrl+C",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(": quit"),
    ]);

    let status = match state.status_banner.as_deref() {
        Some(msg) if !msg.is_empty() => {
            Line::from(Span::styled(msg, Style::default().fg(Color::Yellow)))
        }
        _ => Line::from(Span::styled("Ready.", Style::default().fg(Color::DarkGray))),
    };

    let block = Block::default().borders(Borders::ALL);
    let paragraph = Paragraph::new(vec![hints, status]).block(block);
    frame.render_widget(paragraph, area);
}

fn normalize_tag(tag: &str) -> &str {
    tag.trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(tag.trim())
        .trim()
}

fn is_pass_tag(tag: &str) -> bool {
    normalize_tag(tag).eq_ignore_ascii_case("PASS")
}

fn tag_color(normalized_tag: &str) -> Color {
    match normalized_tag.to_ascii_uppercase().as_str() {
        "PASS" => Color::Green,
        "JITTER" | "LATENCY" => Color::Yellow,
        "FAULT" | "ERROR" => Color::Red,
        "TRUNC" | "TRUNCATE" | "CORRUPT" => Color::Magenta,
        "THROTTLE" | "SLOW" => Color::Cyan,
        "DROP" => Color::LightRed,
        _ => Color::White,
    }
}

fn status_color(status: &str) -> Color {
    let trimmed = status.trim();
    if trimmed.starts_with('2') {
        Color::Green
    } else if trimmed.starts_with('4') {
        Color::Yellow
    } else if trimmed.starts_with('5') {
        Color::Red
    } else {
        Color::White
    }
}

fn format_probability(probability: f64) -> String {
    let pct = probability * 100.0;
    if (pct - pct.round()).abs() < 0.05 {
        format!("{:.0}%", pct.round())
    } else {
        format!("{pct:.1}%")
    }
}

struct TerminalGuard {
    restored: bool,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        Ok(Self { restored: false })
    }

    fn restore(&mut self) -> io::Result<()> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;
        let raw_result = disable_raw_mode();
        let screen_result = execute!(io::stdout(), LeaveAlternateScreen);
        raw_result.and(screen_result)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Runs the interactive terminal UI event loop until the user quits or the command channel closes.
///
/// Uses an RAII guard (plus a chained panic hook) to ensure raw mode and the alternate screen
/// are always restored on normal exit, error return, or panic.
pub async fn run_tui_loop(
    initial_state: TuiState,
    mut updates: mpsc::UnboundedReceiver<TuiUpdate>,
    commands: mpsc::UnboundedSender<TuiCommand>,
) -> io::Result<()> {
    let mut guard = TerminalGuard::enter()?;
    install_restore_panic_hook();

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut state = initial_state;
    terminal.draw(|frame| render_ui(frame, &state))?;

    let mut tick = tokio::time::interval(Duration::from_millis(33));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut updates_closed = false;
    let mut dirty = false;

    'tui: loop {
        tokio::select! {
            maybe_update = updates.recv(), if !updates_closed => {
                match maybe_update {
                    Some(update) => {
                        state.apply_update(update);
                        while let Ok(extra) = updates.try_recv() {
                            state.apply_update(extra);
                        }
                        dirty = true;
                    }
                    None => {
                        updates_closed = true;
                        state.status_banner = Some(
                            "Event stream closed (press q or Ctrl+C to quit).".to_string(),
                        );
                        dirty = true;
                    }
                }
            }
            _ = tick.tick() => {
                while event::poll(Duration::ZERO)? {
                    match event::read()? {
                        Event::Key(key) if key.kind == KeyEventKind::Press => {
                            if let Some(cmd) = handle_key_event(&mut state, key.code, key.modifiers) {
                                let is_quit = cmd == TuiCommand::Quit;
                                let send_failed = commands.send(cmd).is_err();
                                dirty = true;
                                if is_quit || send_failed {
                                    break 'tui;
                                }
                            } else {
                                dirty = true;
                            }
                        }
                        Event::Resize(_, _) => {
                            dirty = true;
                        }
                        _ => {}
                    }
                }
            }
        }

        if dirty {
            terminal.draw(|frame| render_ui(frame, &state))?;
            dirty = false;
        }
    }

    let cursor_result = terminal.show_cursor();
    let restore_result = guard.restore();
    cursor_result.and(restore_result)
}

fn install_restore_panic_hook() {
    use std::sync::Once;
    static HOOK_ONCE: Once = Once::new();
    HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
            prev(info);
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn sample_header() -> TuiHeaderInfo {
        TuiHeaderInfo {
            version: "0.2.0".to_string(),
            seed: 42,
            listen: "127.0.0.1:8080".to_string(),
            upstream: "http://127.0.0.1:3000".to_string(),
            metrics_url: Some("http://127.0.0.1:9090/metrics".to_string()),
            control_url: None,
            watching: true,
        }
    }

    fn sample_rules() -> Vec<TuiRuleRow> {
        vec![
            TuiRuleRow {
                name: "flaky_orders".to_string(),
                method: Some("POST".to_string()),
                path_pattern: "/api/orders".to_string(),
                probability: 0.25,
                action_summary: "http_error 503".to_string(),
                enabled: true,
            },
            TuiRuleRow {
                name: "slow_users".to_string(),
                method: None,
                path_pattern: "/api/users/*".to_string(),
                probability: 0.5,
                action_summary: "latency 200..800ms".to_string(),
                enabled: false,
            },
        ]
    }

    fn render_to_terminal(state: &TuiState, width: u16, height: u16) -> Terminal<TestBackend> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render_ui(frame, state)).unwrap();
        terminal
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn find_fg_color_of(terminal: &Terminal<TestBackend>, needle: &str) -> Option<Color> {
        let buf = terminal.backend().buffer();
        for y in 0..buf.area.height {
            let mut row = String::new();
            for x in 0..buf.area.width {
                row.push_str(buf[(x, y)].symbol());
            }
            if let Some(byte_idx) = row.find(needle) {
                let col = row[..byte_idx].chars().count() as u16;
                return Some(buf[(col, y)].fg);
            }
        }
        None
    }

    #[test]
    fn renders_empty_rules_and_logs() {
        let mut header = sample_header();
        header.watching = false;
        header.metrics_url = None;
        let state = TuiState::new(header, Vec::new());
        let terminal = render_to_terminal(&state, 100, 24);
        let text = buffer_text(&terminal);

        assert!(text.contains("Faultline v0.2.0"));
        assert!(text.contains("seed:42"));
        assert!(text.contains("127.0.0.1:8080 -> http://127.0.0.1:3000"));
        assert!(text.contains("[STATIC]"));
        assert!(text.contains("metrics: off"));
        assert!(text.contains("Rules (0/0)"));
        assert!(text.contains("No rules configured"));
        assert!(text.contains("Live Request Log (0/500)"));
        assert!(text.contains("Waiting for requests..."));
        assert!(text.contains("Space/Enter"));
        assert!(text.contains("q/Ctrl+C"));
        assert!(text.contains("Ready."));
    }

    #[test]
    fn renders_populated_rules_logs_colors_and_banner() {
        let mut state = TuiState::new(sample_header(), sample_rules());
        let entries = [
            ("PASS", "200"),
            ("JITTER", "200"),
            ("[FAULT]", "503"),
            ("TRUNC", "200"),
            ("CORRUPT", "200"),
            ("THROTTLE", "200"),
            ("DROP", "ERR"),
        ];
        for (i, (tag, status)) in entries.iter().enumerate() {
            state.apply_update(TuiUpdate::Log(TuiLogEntry {
                timestamp: format!("12:00:0{i}.000"),
                method: "GET".to_string(),
                path: "/api/test".to_string(),
                tag: (*tag).to_string(),
                status: (*status).to_string(),
                detail: "(detail)".to_string(),
            }));
        }
        state.apply_update(TuiUpdate::StatusBanner(
            "Reloaded faultline.toml (2 rules)".to_string(),
        ));

        let terminal = render_to_terminal(&state, 130, 26);
        let text = buffer_text(&terminal);

        assert!(text.contains("[WATCH]"));
        assert!(text.contains("http://127.0.0.1:9090/metrics"));
        assert!(text.contains("requests: 7"));
        assert!(text.contains("faults: 6"));
        assert!(text.contains("Rules (1/2)"));
        assert!(text.contains("[x]"));
        assert!(text.contains("[ ]"));
        assert!(text.contains("flaky_orders"));
        assert!(text.contains("POST /api/orders"));
        assert!(text.contains("25%"));
        assert!(text.contains("slow_users"));
        assert!(text.contains("* /api/users/*"));
        assert!(text.contains("50%"));
        assert!(text.contains("Reloaded faultline.toml (2 rules)"));
        assert!(text.contains("[PASS]"));
        assert!(text.contains("[FAULT]"));
        assert!(!text.contains("[[FAULT]]"));

        assert_eq!(find_fg_color_of(&terminal, "[PASS]"), Some(Color::Green));
        assert_eq!(find_fg_color_of(&terminal, "[JITTER]"), Some(Color::Yellow));
        assert_eq!(find_fg_color_of(&terminal, "[FAULT]"), Some(Color::Red));
        assert_eq!(find_fg_color_of(&terminal, "[TRUNC]"), Some(Color::Magenta));
        assert_eq!(
            find_fg_color_of(&terminal, "[CORRUPT]"),
            Some(Color::Magenta)
        );
        assert_eq!(find_fg_color_of(&terminal, "[THROTTLE]"), Some(Color::Cyan));
        assert_eq!(find_fg_color_of(&terminal, "[DROP]"), Some(Color::LightRed));
    }

    #[test]
    fn navigation_handles_empty_and_bounds() {
        let mut empty = TuiState::new(sample_header(), Vec::new());
        assert_eq!(
            handle_key_event(&mut empty, KeyCode::Down, KeyModifiers::NONE),
            None
        );
        assert_eq!(empty.selected_rule, 0);
        assert_eq!(
            handle_key_event(&mut empty, KeyCode::Up, KeyModifiers::NONE),
            None
        );
        assert_eq!(empty.selected_rule, 0);
        assert_eq!(
            handle_key_event(&mut empty, KeyCode::Char(' '), KeyModifiers::NONE),
            None
        );
        assert_eq!(
            handle_key_event(&mut empty, KeyCode::Enter, KeyModifiers::NONE),
            None
        );

        let mut state = TuiState::new(sample_header(), sample_rules());
        assert_eq!(state.selected_rule, 0);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Up, KeyModifiers::NONE),
            None
        );
        assert_eq!(state.selected_rule, 0);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('k'), KeyModifiers::NONE),
            None
        );
        assert_eq!(state.selected_rule, 0);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Down, KeyModifiers::NONE),
            None
        );
        assert_eq!(state.selected_rule, 1);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('j'), KeyModifiers::NONE),
            None
        );
        assert_eq!(state.selected_rule, 1);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('k'), KeyModifiers::NONE),
            None
        );
        assert_eq!(state.selected_rule, 0);
    }

    #[test]
    fn handles_toggle_enable_disable_and_quit_commands() {
        let mut state = TuiState::new(sample_header(), sample_rules());
        assert!(state.rules[0].enabled);
        assert!(!state.rules[1].enabled);

        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char(' '), KeyModifiers::NONE),
            Some(TuiCommand::ToggleRule(0))
        );
        assert!(!state.rules[0].enabled);

        handle_key_event(&mut state, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Enter, KeyModifiers::NONE),
            Some(TuiCommand::ToggleRule(1))
        );
        assert!(state.rules[1].enabled);

        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('a'), KeyModifiers::NONE),
            Some(TuiCommand::EnableAll)
        );
        assert!(state.rules.iter().all(|r| r.enabled));

        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('n'), KeyModifiers::NONE),
            Some(TuiCommand::DisableAll)
        );
        assert!(state.rules.iter().all(|r| !r.enabled));

        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('a'), KeyModifiers::CONTROL),
            None
        );
        assert!(state.rules.iter().all(|r| !r.enabled));

        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('q'), KeyModifiers::NONE),
            Some(TuiCommand::Quit)
        );
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('c'), KeyModifiers::CONTROL),
            Some(TuiCommand::Quit)
        );
    }

    #[test]
    fn enforces_500_entry_ring_buffer_and_clamps_refreshed_rules() {
        let mut state = TuiState::new(sample_header(), sample_rules());
        for i in 0..550 {
            let tag = if i % 5 == 0 { "FAULT" } else { "PASS" };
            state.apply_update(TuiUpdate::Log(TuiLogEntry {
                timestamp: "12:00:00.000".to_string(),
                method: "GET".to_string(),
                path: format!("/item/{i}"),
                tag: tag.to_string(),
                status: "200".to_string(),
                detail: String::new(),
            }));
        }

        assert_eq!(state.logs.len(), MAX_LOG_ENTRIES);
        assert_eq!(state.logs.front().unwrap().path, "/item/50");
        assert_eq!(state.logs.back().unwrap().path, "/item/549");
        assert_eq!(state.total_requests, 550);
        assert_eq!(state.total_faults, 110);

        state.selected_rule = 1;
        state.apply_update(TuiUpdate::RulesRefreshed(vec![sample_rules()[0].clone()]));
        assert_eq!(state.selected_rule, 0);

        state.apply_update(TuiUpdate::RulesRefreshed(Vec::new()));
        assert_eq!(state.selected_rule, 0);
    }
}
