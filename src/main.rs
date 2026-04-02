use std::{
    cmp::{Ordering, min},
    collections::{BTreeSet, HashMap},
    env,
    io::{self},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ignore::WalkBuilder;
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{
        Block, BorderType, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Tabs, Wrap,
    },
};
use rusqlite::{
    Connection,
    types::{ToSql, Value, ValueRef},
};
use sqlparser::{dialect::SQLiteDialect, tokenizer::Tokenizer};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "OUTER",
    "ON",
    "INSERT",
    "INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE",
    "CREATE",
    "DROP",
    "ALTER",
    "TABLE",
    "VIEW",
    "INDEX",
    "AS",
    "DISTINCT",
    "GROUP",
    "BY",
    "ORDER",
    "LIMIT",
    "OFFSET",
    "HAVING",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "LIKE",
    "GLOB",
    "BETWEEN",
    "IN",
    "EXISTS",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "UNION",
    "ALL",
    "PRAGMA",
    "ATTACH",
    "DETACH",
    "WITH",
    "RECURSIVE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "VACUUM",
    "ANALYZE",
    "EXPLAIN",
    "ASC",
    "DESC",
    "DEFAULT",
    "PRIMARY",
    "KEY",
    "FOREIGN",
    "REFERENCES",
    "CHECK",
    "UNIQUE",
    "TRIGGER",
    "RETURNING",
];

const SQLITE_FUNCTIONS: &[&str] = &[
    "abs",
    "avg",
    "changes",
    "char",
    "coalesce",
    "count",
    "date",
    "datetime",
    "group_concat",
    "hex",
    "ifnull",
    "instr",
    "json",
    "json_array",
    "json_extract",
    "json_group_array",
    "json_group_object",
    "json_insert",
    "json_object",
    "json_patch",
    "json_remove",
    "json_set",
    "length",
    "lower",
    "ltrim",
    "max",
    "min",
    "printf",
    "quote",
    "random",
    "randomblob",
    "replace",
    "round",
    "rtrim",
    "sign",
    "strftime",
    "substr",
    "sum",
    "time",
    "total",
    "trim",
    "typeof",
    "unicode",
    "upper",
    "zeroblob",
];

const SNIPPETS: &[(&str, &str)] = &[
    ("select_star", "SELECT *\nFROM "),
    ("select_where", "SELECT *\nFROM \nWHERE "),
    ("insert_into", "INSERT INTO  ()\nVALUES ();"),
    ("update_set", "UPDATE \nSET \nWHERE ;"),
    ("delete_where", "DELETE FROM \nWHERE ;"),
    (
        "create_table",
        "CREATE TABLE  (\n    id INTEGER PRIMARY KEY\n);",
    ),
];

fn main() -> Result<()> {
    let mut terminal = setup_terminal()?;
    let result = run(&mut terminal);
    restore_terminal(&mut terminal)?;
    result
}

fn setup_terminal() -> Result<DefaultTerminal> {
    enable_raw_mode().context("failed to enable raw mode")?;
    execute!(io::stdout(), EnterAlternateScreen).context("failed to enter alternate screen")?;
    Ok(ratatui::init())
}

fn restore_terminal(terminal: &mut DefaultTerminal) -> Result<()> {
    ratatui::restore();
    disable_raw_mode().context("failed to disable raw mode")?;
    execute!(io::stdout(), LeaveAlternateScreen).context("failed to leave alternate screen")?;
    terminal.clear().ok();
    Ok(())
}

fn run(terminal: &mut DefaultTerminal) -> Result<()> {
    let mut app = App::new()?;
    while !app.should_quit {
        terminal.draw(|frame| app.render(frame))?;
        if event::poll(Duration::from_millis(120))? {
            let event = event::read()?;
            app.handle_event(event)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Sidebar,
    Tabs,
    Content,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContentFocus {
    Table,
    QueryEditor,
    QueryResults,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerMode {
    Path,
    Fuzzy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarEntryKind {
    Connection,
    Database,
    Folder,
    Table,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueryKind {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompletionKind {
    Keyword,
    Function,
    Table,
    Column,
    Snippet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorMode {
    Insert,
    Normal,
}

struct App {
    picker_root: PathBuf,
    connections: Vec<ConnectionState>,
    active_connection: usize,
    focus: Focus,
    content_focus: ContentFocus,
    sidebar_selected: usize,
    sidebar_scroll: usize,
    sidebar_viewport_rows: usize,
    status: String,
    modal: Option<Modal>,
    should_quit: bool,
}

struct ConnectionState {
    path: PathBuf,
    display_name: String,
    conn: Connection,
    schema: SchemaCache,
    expanded: bool,
    tabs: Vec<TabState>,
    active_tab: usize,
    next_query_id: usize,
}

struct SchemaCache {
    databases: Vec<DatabaseSchema>,
}

struct DatabaseSchema {
    name: String,
    expanded: bool,
    tables_expanded: bool,
    tables: Vec<TableSchema>,
}

#[derive(Clone)]
struct TableSchema {
    database: String,
    name: String,
    columns: Vec<ColumnSchema>,
    has_rowid: bool,
}

#[derive(Clone)]
struct ColumnSchema {
    name: String,
    declared_type: String,
    pk_position: i64,
}

enum TabState {
    Table(TableTabState),
    Query(QueryTabState),
}

struct TableTabState {
    database: String,
    table: String,
    title: String,
    columns: Vec<ColumnSchema>,
    rows: Vec<RowData>,
    page: usize,
    page_size: usize,
    selected_row: usize,
    selected_col: usize,
    scroll_row: usize,
    scroll_col: usize,
    viewport_rows: usize,
    total_loaded: usize,
    total_rows: usize,
    total_pages: usize,
    can_edit: bool,
    last_message: String,
}

struct RowData {
    cells: Vec<String>,
    rowid: Option<i64>,
    pk_values: Vec<Value>,
}

struct QueryTabState {
    title: String,
    editor: EditorState,
    result: QueryResultView,
    history: Vec<String>,
    history_index: Option<usize>,
    last_message: String,
}

struct QueryResultView {
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    selected_row: usize,
    selected_col: usize,
    scroll_row: usize,
    scroll_col: usize,
    message: String,
}

struct EditorState {
    lines: Vec<String>,
    cursor_row: usize,
    cursor_col: usize,
    scroll_row: usize,
    scroll_col: usize,
    mode: EditorMode,
    completion: CompletionPopup,
}

struct CompletionPopup {
    visible: bool,
    selected: usize,
    items: Vec<CompletionItem>,
    token_start: usize,
    token_end: usize,
}

#[derive(Clone)]
struct CompletionItem {
    label: String,
    insert_text: String,
    detail: String,
    kind: CompletionKind,
}

enum Modal {
    OpenConnection(OpenConnectionModal),
    EditCell(EditCellModal),
}

struct OpenConnectionModal {
    mode: PickerMode,
    root_display: String,
    root_path: PathBuf,
    input: String,
    candidates: Vec<PathBuf>,
    filtered: Vec<PathBuf>,
    selected: usize,
}

struct EditCellModal {
    connection_index: usize,
    tab_index: usize,
    row_index: usize,
    col_index: usize,
    input: String,
}

struct SidebarEntry {
    kind: SidebarEntryKind,
    connection_index: usize,
    database_name: Option<String>,
    table_name: Option<String>,
    depth: usize,
    label: String,
    expanded: bool,
}

enum ModalCommand {
    Keep,
    Close,
    OpenConnection(PathBuf),
    CommitEdit {
        connection_index: usize,
        tab_index: usize,
        row_index: usize,
        col_index: usize,
        input: String,
    },
}

impl App {
    fn new() -> Result<Self> {
        let current_dir = env::current_dir().context("failed to determine current directory")?;
        Ok(Self {
            picker_root: current_dir,
            connections: Vec::new(),
            active_connection: 0,
            focus: Focus::Sidebar,
            content_focus: ContentFocus::Table,
            sidebar_selected: 0,
            sidebar_scroll: 0,
            sidebar_viewport_rows: 16,
            status: "Press o to open a SQLite file, t for a query tab, Tab to move focus.".into(),
            modal: None,
            should_quit: false,
        })
    }

    fn render(&mut self, frame: &mut Frame) {
        let outer = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(frame.area());
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(34), Constraint::Min(40)])
            .split(outer[0]);
        self.render_sidebar(frame, body[0]);
        self.render_workspace(frame, body[1]);
        self.render_status(frame, outer[1]);
        if self.modal.is_some() {
            self.render_modal(frame);
        }
    }

    fn render_sidebar(&mut self, frame: &mut Frame, area: Rect) {
        let entries = self.sidebar_entries();
        if self.sidebar_selected >= entries.len() && !entries.is_empty() {
            self.sidebar_selected = entries.len() - 1;
        }
        self.sidebar_viewport_rows = area.height.saturating_sub(2) as usize;
        clamp_sidebar_scroll(
            entries.len(),
            &mut self.sidebar_selected,
            &mut self.sidebar_scroll,
            self.sidebar_viewport_rows,
        );

        let visible_entries = entries
            .iter()
            .skip(self.sidebar_scroll)
            .take(self.sidebar_viewport_rows.max(1))
            .collect::<Vec<_>>();

        let items = if entries.is_empty() {
            vec![ListItem::new(Line::from("No connections"))]
        } else {
            visible_entries
                .iter()
                .map(|entry| {
                    let prefix = match entry.kind {
                        SidebarEntryKind::Connection
                        | SidebarEntryKind::Database
                        | SidebarEntryKind::Folder => {
                            if entry.expanded {
                                "▾"
                            } else {
                                "▸"
                            }
                        }
                        SidebarEntryKind::Table => "•",
                    };
                    let icon = match entry.kind {
                        SidebarEntryKind::Connection => "db",
                        SidebarEntryKind::Database => "::",
                        SidebarEntryKind::Folder => "[]",
                        SidebarEntryKind::Table => "tb",
                    };
                    let mut spans = Vec::new();
                    spans.push(Span::raw("  ".repeat(entry.depth)));
                    spans.push(Span::styled(prefix, Style::default().fg(Color::Gray)));
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(icon, Style::default().fg(Color::Cyan)));
                    spans.push(Span::raw(" "));
                    spans.push(Span::raw(entry.label.clone()));
                    ListItem::new(Line::from(spans))
                })
                .collect()
        };

        let block = Block::bordered()
            .title("Connections")
            .border_type(BorderType::Rounded)
            .border_style(self.focus_style(Focus::Sidebar));
        let list = List::new(items)
            .block(block)
            .highlight_style(Style::default().bg(Color::Rgb(44, 58, 88)).fg(Color::White))
            .highlight_symbol(" ");
        let mut state = ListState::default();
        if !entries.is_empty() {
            state.select(Some(
                self.sidebar_selected.saturating_sub(self.sidebar_scroll),
            ));
        }
        frame.render_stateful_widget(list, area, &mut state);
    }

    fn render_workspace(&mut self, frame: &mut Frame, area: Rect) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(8)])
            .split(area);

        let titles: Vec<Line> = self
            .active_connection()
            .map(|connection| {
                connection
                    .tabs
                    .iter()
                    .map(|tab| Line::from(tab.title().to_owned()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| vec![Line::from("Welcome")]);
        let active_tab = self.active_connection().map(|c| c.active_tab).unwrap_or(0);
        let connection_title = self
            .active_connection()
            .map(|c| c.display_name.clone())
            .unwrap_or_else(|| "No connection".into());
        let tabs = Tabs::new(titles)
            .select(active_tab.min(usize::MAX))
            .block(
                Block::bordered()
                    .title(format!("Workspace: {connection_title}"))
                    .border_type(BorderType::Rounded)
                    .border_style(self.focus_style(Focus::Tabs)),
            )
            .highlight_style(
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::LightCyan)
                    .add_modifier(Modifier::BOLD),
            )
            .style(Style::default().fg(Color::Gray));
        frame.render_widget(tabs, chunks[0]);

        if self.connections.is_empty() {
            let welcome = Paragraph::new(Text::from(vec![
                Line::from("sqliteviewer".bold().cyan()),
                Line::from(""),
                Line::from("Open a database with o."),
                Line::from("Create a query tab with t once connected."),
                Line::from("Navigate tables with vim keys in the grid."),
            ]))
            .block(Block::bordered().border_type(BorderType::Rounded))
            .alignment(Alignment::Center);
            frame.render_widget(welcome, chunks[1]);
            return;
        }

        let visible_table_rows = chunks[1].height.saturating_sub(5) as usize;
        if let Some(connection_index) = self.active_connection_index() {
            let active_tab = self.connections[connection_index].active_tab;
            if let Some(TabState::Table(table)) =
                self.connections[connection_index].tabs.get_mut(active_tab)
            {
                table.viewport_rows = visible_table_rows.max(1);
            }
        }

        if let Some(tab) = self.active_tab() {
            match tab {
                TabState::Table(table) => self.render_table_tab(frame, chunks[1], table),
                TabState::Query(query) => self.render_query_tab(frame, chunks[1], query),
            }
        }
    }

    fn render_table_tab(&self, frame: &mut Frame, area: Rect, table: &TableTabState) {
        let visible = visible_columns(
            &table.columns,
            &table.rows,
            table.scroll_col,
            area.width.saturating_sub(4) as usize,
        );
        let header_cells = visible
            .iter()
            .map(|(_, width, column)| {
                Cell::from(fit_cell(&column.name, *width)).style(
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::LightCyan)
                        .add_modifier(Modifier::BOLD),
                )
            })
            .collect::<Vec<_>>();
        let widths = visible
            .iter()
            .map(|(_, width, _)| Constraint::Length(*width as u16 + 1))
            .collect::<Vec<_>>();
        let rows = table
            .rows
            .iter()
            .enumerate()
            .skip(table.scroll_row)
            .take(area.height.saturating_sub(5) as usize)
            .map(|(row_index, row)| {
                let cells = visible
                    .iter()
                    .map(|(column_index, width, _)| {
                        let content = row.cells.get(*column_index).cloned().unwrap_or_default();
                        let mut style = Style::default().fg(Color::White);
                        if row_index == table.selected_row
                            && *column_index == table.selected_col
                            && self.focus == Focus::Content
                            && self.content_focus == ContentFocus::Table
                        {
                            style = style
                                .bg(Color::Rgb(70, 92, 138))
                                .add_modifier(Modifier::BOLD);
                        } else if row_index == table.selected_row {
                            style = style.bg(Color::Rgb(34, 44, 66));
                        }
                        Cell::from(fit_cell(&content, *width)).style(style)
                    })
                    .collect::<Vec<_>>();
                Row::new(cells)
            })
            .collect::<Vec<_>>();

        let block = Block::bordered()
            .title(format!(
                "{}.{}  page {}/{}  rows {}-{} of {}  {}",
                table.database,
                table.table,
                table.page + 1,
                table.total_pages.max(1),
                if table.total_rows == 0 {
                    0
                } else {
                    table.page * table.page_size + 1
                },
                if table.total_rows == 0 {
                    0
                } else {
                    table.page * table.page_size + table.total_loaded
                },
                table.total_rows,
                if table.can_edit {
                    "editable"
                } else {
                    "read-only"
                }
            ))
            .border_type(BorderType::Rounded)
            .border_style(
                if self.focus == Focus::Content && self.content_focus == ContentFocus::Table {
                    Style::default().fg(Color::LightCyan)
                } else {
                    Style::default().fg(Color::Gray)
                },
            );

        let table_widget = ratatui::widgets::Table::new(rows, widths)
            .header(Row::new(header_cells))
            .block(block)
            .column_spacing(0)
            .row_highlight_style(Style::default().bg(Color::Rgb(34, 44, 66)));
        frame.render_widget(table_widget, area);
    }

    fn render_query_tab(&self, frame: &mut Frame, area: Rect, query: &QueryTabState) {
        let vertical = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(area);

        self.render_editor(frame, vertical[0], query);
        self.render_result_grid(frame, vertical[1], query);
        if query.editor.completion.visible {
            self.render_completion_popup(frame, vertical[0], &query.editor);
        }
    }

    fn render_editor(&self, frame: &mut Frame, area: Rect, query: &QueryTabState) {
        let block = Block::bordered()
            .title(format!(
                "{}  {}  Ctrl+Enter/F5 run current statement",
                query.title,
                match query.editor.mode {
                    EditorMode::Insert => "INSERT",
                    EditorMode::Normal => "NORMAL",
                }
            ))
            .border_type(BorderType::Rounded)
            .border_style(
                if self.focus == Focus::Content && self.content_focus == ContentFocus::QueryEditor {
                    Style::default().fg(Color::LightCyan)
                } else {
                    Style::default().fg(Color::Gray)
                },
            );
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let visible_lines = query
            .editor
            .lines
            .iter()
            .enumerate()
            .skip(query.editor.scroll_row)
            .take(inner.height as usize)
            .map(|(index, line)| {
                let number = format!("{:>3} ", index + 1);
                let mut spans = vec![Span::styled(number, Style::default().fg(Color::DarkGray))];
                spans.extend(highlight_sql_line(line, query.editor.scroll_col));
                Line::from(spans)
            })
            .collect::<Vec<_>>();
        let paragraph = Paragraph::new(Text::from(visible_lines)).wrap(Wrap { trim: false });
        frame.render_widget(paragraph, inner);

        if self.focus == Focus::Content && self.content_focus == ContentFocus::QueryEditor {
            let cursor_y = inner.y
                + (query
                    .editor
                    .cursor_row
                    .saturating_sub(query.editor.scroll_row)) as u16;
            let visible_prefix = slice_visible(
                &query.editor.lines[query.editor.cursor_row],
                query.editor.scroll_col,
                query.editor.cursor_col,
            );
            let cursor_x = inner.x + 4 + UnicodeWidthStr::width(visible_prefix.as_str()) as u16;
            if cursor_y < inner.bottom() && cursor_x < inner.right() {
                frame.set_cursor_position((cursor_x, cursor_y));
            }
        }
    }

    fn render_result_grid(&self, frame: &mut Frame, area: Rect, query: &QueryTabState) {
        let widths = visible_string_columns(
            &query.result.columns,
            &query.result.rows,
            query.result.scroll_col,
            area.width.saturating_sub(4) as usize,
        );
        let header = widths
            .iter()
            .map(|(_, width, value)| {
                Cell::from(fit_cell(value, *width)).style(
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::LightCyan)
                        .add_modifier(Modifier::BOLD),
                )
            })
            .collect::<Vec<_>>();
        let constraints = widths
            .iter()
            .map(|(_, width, _)| Constraint::Length(*width as u16 + 1))
            .collect::<Vec<_>>();
        let rows = query
            .result
            .rows
            .iter()
            .enumerate()
            .skip(query.result.scroll_row)
            .take(area.height.saturating_sub(5) as usize)
            .map(|(row_index, row)| {
                let cells = widths
                    .iter()
                    .map(|(col_index, width, _)| {
                        let content = row.get(*col_index).cloned().unwrap_or_default();
                        let mut style = Style::default().fg(Color::White);
                        if row_index == query.result.selected_row
                            && *col_index == query.result.selected_col
                            && self.focus == Focus::Content
                            && self.content_focus == ContentFocus::QueryResults
                        {
                            style = style
                                .bg(Color::Rgb(70, 92, 138))
                                .add_modifier(Modifier::BOLD);
                        } else if row_index == query.result.selected_row {
                            style = style.bg(Color::Rgb(34, 44, 66));
                        }
                        Cell::from(fit_cell(&content, *width)).style(style)
                    })
                    .collect::<Vec<_>>();
                Row::new(cells)
            })
            .collect::<Vec<_>>();
        let block = Block::bordered()
            .title(query.result.message.clone())
            .border_type(BorderType::Rounded)
            .border_style(
                if self.focus == Focus::Content && self.content_focus == ContentFocus::QueryResults
                {
                    Style::default().fg(Color::LightCyan)
                } else {
                    Style::default().fg(Color::Gray)
                },
            );
        let widget = ratatui::widgets::Table::new(rows, constraints)
            .header(Row::new(header))
            .block(block)
            .column_spacing(0);
        frame.render_widget(widget, area);
    }

    fn render_completion_popup(&self, frame: &mut Frame, area: Rect, editor: &EditorState) {
        let popup_height = min(editor.completion.items.len(), 8) as u16 + 2;
        let popup_width = 48;
        let y = (area.y + (editor.cursor_row.saturating_sub(editor.scroll_row)) as u16 + 2)
            .min(area.bottom().saturating_sub(popup_height));
        let x = (area.x + 6 + (editor.cursor_col.saturating_sub(editor.scroll_col)) as u16)
            .min(area.right().saturating_sub(popup_width));
        let rect = Rect::new(x, y, popup_width, popup_height);
        let items = editor
            .completion
            .items
            .iter()
            .map(|item| {
                let kind = match item.kind {
                    CompletionKind::Keyword => "kw",
                    CompletionKind::Function => "fn",
                    CompletionKind::Table => "tb",
                    CompletionKind::Column => "col",
                    CompletionKind::Snippet => "snip",
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{kind:<4}"),
                        Style::default().fg(Color::LightMagenta),
                    ),
                    Span::raw(item.label.clone()),
                    Span::styled(
                        format!("  {}", item.detail),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]))
            })
            .collect::<Vec<_>>();
        let widget = List::new(items)
            .block(
                Block::bordered()
                    .title("Completion")
                    .border_style(Style::default().fg(Color::LightCyan)),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::Rgb(44, 58, 88))
                    .add_modifier(Modifier::BOLD),
            );
        let mut state = ListState::default();
        state.select(Some(
            editor
                .completion
                .selected
                .min(editor.completion.items.len().saturating_sub(1)),
        ));
        frame.render_widget(Clear, rect);
        frame.render_stateful_widget(widget, rect, &mut state);
    }

    fn render_status(&self, frame: &mut Frame, area: Rect) {
        let left = self.status.clone();
        let right = "o open  t query  Enter open  e edit  r refresh  x close tab  q quit";
        let gap = area
            .width
            .saturating_sub((left.width() + right.width()) as u16 + 1) as usize;
        let line = Line::from(vec![
            Span::styled(left, Style::default().fg(Color::LightGreen)),
            Span::raw(" ".repeat(gap)),
            Span::styled(right, Style::default().fg(Color::Gray)),
        ]);
        frame.render_widget(Paragraph::new(line), area);
    }

    fn render_modal(&mut self, frame: &mut Frame) {
        let modal = self.modal.as_ref().unwrap();
        match modal {
            Modal::OpenConnection(open) => {
                let area = centered_rect(80, 70, frame.area());
                frame.render_widget(Clear, area);
                let block = Block::bordered()
                    .title("Open SQLite Database")
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(Color::LightCyan));
                let inner = block.inner(area);
                frame.render_widget(block, area);
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(3),
                        Constraint::Length(3),
                        Constraint::Min(5),
                    ])
                    .split(inner);
                let mode_text = format!(
                    "Mode: {}  Indexed from: {}  (Tab toggles, Enter opens, Esc closes)",
                    if open.mode == PickerMode::Path {
                        "Path"
                    } else {
                        "Fuzzy picker"
                    },
                    open.root_display
                );
                frame.render_widget(Paragraph::new(mode_text), chunks[0]);
                let input = Paragraph::new(open.input.clone())
                    .block(Block::bordered().title("Path or search"))
                    .style(Style::default().fg(Color::White));
                frame.render_widget(input, chunks[1]);

                let items = if open.filtered.is_empty() {
                    vec![ListItem::new(Line::from("No matching files"))]
                } else {
                    open.filtered
                        .iter()
                        .map(|path| ListItem::new(Line::from(display_picker_path(path))))
                        .collect::<Vec<_>>()
                };
                let widget = List::new(items)
                    .block(Block::bordered().title("Picker"))
                    .highlight_style(
                        Style::default()
                            .bg(Color::Rgb(44, 58, 88))
                            .add_modifier(Modifier::BOLD),
                    );
                let mut state = ListState::default();
                if !open.filtered.is_empty() {
                    state.select(Some(open.selected.min(open.filtered.len() - 1)));
                }
                frame.render_stateful_widget(widget, chunks[2], &mut state);
                frame.set_cursor_position((
                    chunks[1].x + 1 + open.input.width() as u16,
                    chunks[1].y + 1,
                ));
            }
            Modal::EditCell(edit) => {
                let area = centered_rect(60, 26, frame.area());
                frame.render_widget(Clear, area);
                let block = Block::bordered()
                    .title("Edit Cell")
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(Color::LightCyan));
                let inner = block.inner(area);
                frame.render_widget(block, area);
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(2),
                        Constraint::Length(3),
                        Constraint::Length(2),
                    ])
                    .split(inner);
                frame.render_widget(
                    Paragraph::new("Enter saves, Esc cancels. Use NULL to store a SQL NULL."),
                    chunks[0],
                );
                let input =
                    Paragraph::new(edit.input.clone()).block(Block::bordered().title("Value"));
                frame.render_widget(input, chunks[1]);
                frame.render_widget(
                    Paragraph::new(
                        "Cell updates use rowid when available, otherwise the primary key.",
                    ),
                    chunks[2],
                );
                frame.set_cursor_position((
                    chunks[1].x + 1 + edit.input.width() as u16,
                    chunks[1].y + 1,
                ));
            }
        }
    }

    fn handle_event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            Event::Mouse(mouse) => {
                if matches!(mouse.kind, MouseEventKind::ScrollDown) {
                    self.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))?;
                } else if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    self.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE))?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }

        match (key.code, key.modifiers) {
            (KeyCode::Char('q'), KeyModifiers::NONE) => {
                self.should_quit = true;
                Ok(())
            }
            (KeyCode::Char('o'), KeyModifiers::NONE) => {
                self.modal = Some(Modal::OpenConnection(OpenConnectionModal::new(
                    &self.picker_root,
                )));
                Ok(())
            }
            (KeyCode::Char('t'), KeyModifiers::NONE) => {
                self.create_query_tab()?;
                Ok(())
            }
            (KeyCode::Tab, _) => {
                self.cycle_focus();
                Ok(())
            }
            (KeyCode::BackTab, _) => {
                self.cycle_focus_back();
                Ok(())
            }
            (KeyCode::Char('x'), KeyModifiers::NONE)
            | (KeyCode::Char('w'), KeyModifiers::CONTROL) => {
                self.close_active_tab();
                Ok(())
            }
            _ => match self.focus {
                Focus::Sidebar => self.handle_sidebar_key(key),
                Focus::Tabs => self.handle_tabs_key(key),
                Focus::Content => self.handle_content_key(key),
            },
        }
    }

    fn handle_modal_key(&mut self, key: KeyEvent) -> Result<()> {
        let command = match self.modal.as_mut().unwrap() {
            Modal::OpenConnection(open) => open.handle_key(key),
            Modal::EditCell(edit) => edit.handle_key(key),
        };
        match command {
            ModalCommand::Keep => {}
            ModalCommand::Close => self.modal = None,
            ModalCommand::OpenConnection(path) => {
                self.open_connection(path)?;
                self.modal = None;
            }
            ModalCommand::CommitEdit {
                connection_index,
                tab_index,
                row_index,
                col_index,
                input,
            } => {
                self.commit_cell_edit(connection_index, tab_index, row_index, col_index, input)?;
                self.modal = None;
            }
        }
        Ok(())
    }

    fn handle_sidebar_key(&mut self, key: KeyEvent) -> Result<()> {
        let entries = self.sidebar_entries();
        if entries.is_empty() {
            return Ok(());
        }

        match (key.code, key.modifiers) {
            (KeyCode::Char('j'), _) | (KeyCode::Down, _) => move_sidebar_down(self, entries.len()),
            (KeyCode::Char('k'), _) | (KeyCode::Up, _) => move_sidebar_up(self),
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                move_sidebar_half_page_down(self, entries.len())
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => move_sidebar_half_page_up(self),
            (KeyCode::Char('g'), _) => move_sidebar_first(self),
            (KeyCode::Char('G'), _) => move_sidebar_last(self, entries.len()),
            (KeyCode::Char('l'), _) | (KeyCode::Right, _) => {
                self.expand_sidebar_entry(&entries[self.sidebar_selected])?
            }
            (KeyCode::Char('h'), _) | (KeyCode::Left, _) => {
                self.collapse_sidebar_entry(&entries[self.sidebar_selected])
            }
            (KeyCode::Enter, _) => self.activate_sidebar_entry(&entries[self.sidebar_selected])?,
            _ => {}
        }
        clamp_sidebar_scroll(
            self.sidebar_entries().len(),
            &mut self.sidebar_selected,
            &mut self.sidebar_scroll,
            self.sidebar_viewport_rows,
        );
        self.sync_sidebar_context();
        Ok(())
    }

    fn handle_tabs_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(connection_index) = self.active_connection_index() else {
            return Ok(());
        };
        let connection = &mut self.connections[connection_index];
        if connection.tabs.is_empty() {
            return Ok(());
        }
        match key.code {
            KeyCode::Char('H') | KeyCode::Left => {
                connection.active_tab = connection.active_tab.saturating_sub(1);
            }
            KeyCode::Char('L') | KeyCode::Right => {
                connection.active_tab = min(
                    connection.active_tab + 1,
                    connection.tabs.len().saturating_sub(1),
                );
            }
            KeyCode::Enter => {
                let content_focus = match connection.tabs[connection.active_tab] {
                    TabState::Table(_) => ContentFocus::Table,
                    TabState::Query(_) => ContentFocus::QueryEditor,
                };
                self.focus = Focus::Content;
                self.content_focus = content_focus;
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_content_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(connection_index) = self.active_connection_index() else {
            return Ok(());
        };
        let active_tab = self.connections[connection_index].active_tab;
        match self.connections[connection_index].tabs.get(active_tab) {
            Some(TabState::Table(_)) => self.handle_table_key(connection_index, active_tab, key),
            Some(TabState::Query(_)) => self.handle_query_key(connection_index, key),
            None => Ok(()),
        }
    }

    fn handle_table_key(
        &mut self,
        connection_index: usize,
        tab_index: usize,
        key: KeyEvent,
    ) -> Result<()> {
        let mut should_reload = false;
        let mut should_edit = false;
        let mut reset_position = false;
        let Some(TabState::Table(table)) =
            self.connections[connection_index].tabs.get_mut(tab_index)
        else {
            return Ok(());
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => move_row_down(table),
            KeyCode::Char('k') | KeyCode::Up => move_row_up(table),
            KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
                move_row_half_page_down(table)
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                move_row_half_page_up(table)
            }
            KeyCode::Char('h') | KeyCode::Left => {
                table.selected_col = table.selected_col.saturating_sub(1)
            }
            KeyCode::Char('l') | KeyCode::Right => {
                table.selected_col = min(
                    table.selected_col + 1,
                    table.columns.len().saturating_sub(1),
                );
            }
            KeyCode::Char('g') => table.selected_row = 0,
            KeyCode::Char('G') => {
                if !table.rows.is_empty() {
                    table.selected_row = table.rows.len() - 1;
                }
            }
            KeyCode::PageDown => {
                if table.page + 1 < table.total_pages.max(1) {
                    table.page += 1;
                    should_reload = true;
                    reset_position = true;
                }
            }
            KeyCode::PageUp => {
                if table.page > 0 {
                    table.page = table.page.saturating_sub(1);
                    should_reload = true;
                    reset_position = true;
                }
            }
            KeyCode::Char('n') => {
                if table.page + 1 < table.total_pages.max(1) {
                    table.page += 1;
                    should_reload = true;
                    reset_position = true;
                }
            }
            KeyCode::Char('N') => {
                if table.page > 0 {
                    table.page = table.page.saturating_sub(1);
                    should_reload = true;
                    reset_position = true;
                }
            }
            KeyCode::Char(']') => {
                let last_page = table.total_pages.saturating_sub(1);
                if table.page != last_page {
                    table.page = last_page;
                    should_reload = true;
                    reset_position = true;
                }
            }
            KeyCode::Char('[') => {
                if table.page != 0 {
                    table.page = 0;
                    should_reload = true;
                    reset_position = true;
                }
            }
            KeyCode::Char('r') => should_reload = true,
            KeyCode::Char('e') => should_edit = true,
            _ => {}
        }
        if reset_position {
            table.selected_row = 0;
            table.scroll_row = 0;
        }
        clamp_table_scroll(table);
        let _ = table;
        if should_reload {
            self.reload_table(connection_index, tab_index)?;
        }
        if should_edit {
            self.start_cell_edit(connection_index, tab_index)?;
        }
        Ok(())
    }

    fn handle_query_key(&mut self, connection_index: usize, key: KeyEvent) -> Result<()> {
        let active_tab = self.connections[connection_index].active_tab;
        if self.content_focus == ContentFocus::QueryResults {
            let mut should_execute = false;
            let Some(TabState::Query(query)) =
                self.connections[connection_index].tabs.get_mut(active_tab)
            else {
                return Ok(());
            };
            match key.code {
                KeyCode::Char('j') | KeyCode::Down => move_result_down(&mut query.result),
                KeyCode::Char('k') | KeyCode::Up => move_result_up(&mut query.result),
                KeyCode::Char('h') | KeyCode::Left => {
                    query.result.selected_col = query.result.selected_col.saturating_sub(1)
                }
                KeyCode::Char('l') | KeyCode::Right => {
                    query.result.selected_col = min(
                        query.result.selected_col + 1,
                        query.result.columns.len().saturating_sub(1),
                    );
                }
                KeyCode::Tab => self.content_focus = ContentFocus::QueryEditor,
                KeyCode::Char('r') => should_execute = true,
                _ => {}
            }
            clamp_result_scroll(&mut query.result);
            let _ = query;
            if should_execute {
                self.execute_query_tab(connection_index)?;
            }
            return Ok(());
        }

        let Some(TabState::Query(query)) =
            self.connections[connection_index].tabs.get_mut(active_tab)
        else {
            return Ok(());
        };

        if query.editor.completion.visible {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    query.editor.completion.selected =
                        query.editor.completion.selected.saturating_sub(1);
                    return Ok(());
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if !query.editor.completion.items.is_empty() {
                        query.editor.completion.selected = min(
                            query.editor.completion.selected + 1,
                            query.editor.completion.items.len() - 1,
                        );
                    }
                    return Ok(());
                }
                KeyCode::Tab | KeyCode::Enter => {
                    query.editor.apply_completion();
                    self.refresh_completion(connection_index);
                    return Ok(());
                }
                KeyCode::Esc => {
                    query.editor.completion.visible = false;
                    return Ok(());
                }
                _ => {}
            }
        }

        match (key.code, key.modifiers) {
            (KeyCode::F(5), _) | (KeyCode::Enter, KeyModifiers::CONTROL) => {
                self.execute_query_tab(connection_index)?;
            }
            (KeyCode::Char('p'), KeyModifiers::CONTROL) => {
                self.recall_query_history(connection_index, true)
            }
            (KeyCode::Char('n'), KeyModifiers::CONTROL) => {
                self.recall_query_history(connection_index, false)
            }
            (KeyCode::Tab, _) => self.content_focus = ContentFocus::QueryResults,
            (KeyCode::Esc, _) => {
                query.editor.mode = match query.editor.mode {
                    EditorMode::Insert => EditorMode::Normal,
                    EditorMode::Normal => EditorMode::Insert,
                };
            }
            (KeyCode::Up, _) => query.editor.move_up(),
            (KeyCode::Down, _) => query.editor.move_down(),
            (KeyCode::Left, _) => query.editor.move_left(),
            (KeyCode::Right, _) => query.editor.move_right(),
            (KeyCode::Char('h'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_left()
            }
            (KeyCode::Char('j'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_down()
            }
            (KeyCode::Char('k'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_up()
            }
            (KeyCode::Char('l'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_right()
            }
            (KeyCode::Char('0'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_line_start()
            }
            (KeyCode::Char('$'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_line_end()
            }
            (KeyCode::Char('A'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_line_end();
                query.editor.mode = EditorMode::Insert;
            }
            (KeyCode::Char('I'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_line_start();
                query.editor.mode = EditorMode::Insert;
            }
            (KeyCode::Char('a'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.move_right();
                query.editor.mode = EditorMode::Insert;
            }
            (KeyCode::Char('i'), _) if query.editor.mode == EditorMode::Normal => {
                query.editor.mode = EditorMode::Insert
            }
            (_, _) if query.editor.mode == EditorMode::Insert => {
                if self.handle_editor_insert_key(connection_index, key)? {
                    self.refresh_completion(connection_index);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_editor_insert_key(&mut self, connection_index: usize, key: KeyEvent) -> Result<bool> {
        let active_tab = self.connections[connection_index].active_tab;
        let Some(TabState::Query(query)) =
            self.connections[connection_index].tabs.get_mut(active_tab)
        else {
            return Ok(false);
        };
        let changed = match key.code {
            KeyCode::Backspace => {
                query.editor.backspace();
                true
            }
            KeyCode::Delete => {
                query.editor.delete();
                true
            }
            KeyCode::Enter => {
                query.editor.insert_newline();
                true
            }
            KeyCode::Tab => {
                query.editor.insert_str("    ");
                true
            }
            KeyCode::Char(' ') if key.modifiers == KeyModifiers::CONTROL => false,
            KeyCode::Char(c)
                if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
            {
                query.editor.insert_char(c);
                true
            }
            _ => false,
        };
        Ok(changed)
    }

    fn create_query_tab(&mut self) -> Result<()> {
        let Some(connection) = self.active_connection_mut() else {
            self.status = "Open a database first.".into();
            return Ok(());
        };
        let title = format!("Query {}", connection.next_query_id);
        connection.next_query_id += 1;
        connection.tabs.push(TabState::Query(QueryTabState {
            title,
            editor: EditorState::default(),
            result: QueryResultView::default(),
            history: Vec::new(),
            history_index: None,
            last_message: "Ready".into(),
        }));
        connection.active_tab = connection.tabs.len() - 1;
        self.focus = Focus::Content;
        self.content_focus = ContentFocus::QueryEditor;
        self.status = "Opened a new query tab.".into();
        Ok(())
    }

    fn recall_query_history(&mut self, connection_index: usize, previous: bool) {
        let active_tab = self.connections[connection_index].active_tab;
        let Some(TabState::Query(query)) =
            self.connections[connection_index].tabs.get_mut(active_tab)
        else {
            return;
        };
        if query.history.is_empty() {
            self.status = "No query history for this connection yet.".into();
            return;
        }
        let next_index = match query.history_index {
            Some(index) if previous => index.saturating_sub(1),
            Some(index) => min(index + 1, query.history.len().saturating_sub(1)),
            None if previous => query.history.len().saturating_sub(1),
            None => 0,
        };
        query.history_index = Some(next_index);
        query.editor = EditorState::from_text(query.history[next_index].clone());
        self.status = format!("Loaded query history item {}", next_index + 1);
    }

    fn close_active_tab(&mut self) {
        let Some(connection) = self.active_connection_mut() else {
            return;
        };
        if connection.tabs.is_empty() {
            return;
        }
        connection.tabs.remove(connection.active_tab);
        if connection.tabs.is_empty() {
            connection.active_tab = 0;
            self.content_focus = ContentFocus::Table;
        } else {
            connection.active_tab = connection.active_tab.min(connection.tabs.len() - 1);
        }
        self.status = "Closed tab.".into();
    }

    fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            Focus::Sidebar => Focus::Tabs,
            Focus::Tabs => {
                self.content_focus = match self.active_tab() {
                    Some(TabState::Query(_)) => ContentFocus::QueryEditor,
                    _ => ContentFocus::Table,
                };
                Focus::Content
            }
            Focus::Content => match self.active_tab() {
                Some(TabState::Query(_)) => {
                    self.content_focus = match self.content_focus {
                        ContentFocus::QueryEditor => ContentFocus::QueryResults,
                        _ => {
                            self.focus = Focus::Sidebar;
                            ContentFocus::QueryEditor
                        }
                    };
                    if self.focus == Focus::Sidebar {
                        Focus::Sidebar
                    } else {
                        Focus::Content
                    }
                }
                _ => Focus::Sidebar,
            },
        };
    }

    fn cycle_focus_back(&mut self) {
        self.focus = match self.focus {
            Focus::Sidebar => Focus::Content,
            Focus::Tabs => Focus::Sidebar,
            Focus::Content => {
                if matches!(self.active_tab(), Some(TabState::Query(_)))
                    && self.content_focus == ContentFocus::QueryResults
                {
                    self.content_focus = ContentFocus::QueryEditor;
                    Focus::Content
                } else {
                    Focus::Tabs
                }
            }
        };
    }

    fn sidebar_entries(&self) -> Vec<SidebarEntry> {
        let mut entries = Vec::new();
        for (connection_index, connection) in self.connections.iter().enumerate() {
            entries.push(SidebarEntry {
                kind: SidebarEntryKind::Connection,
                connection_index,
                database_name: None,
                table_name: None,
                depth: 0,
                label: connection.display_name.clone(),
                expanded: connection.expanded,
            });
            if !connection.expanded {
                continue;
            }
            for database in &connection.schema.databases {
                entries.push(SidebarEntry {
                    kind: SidebarEntryKind::Database,
                    connection_index,
                    database_name: Some(database.name.clone()),
                    table_name: None,
                    depth: 1,
                    label: database.name.clone(),
                    expanded: database.expanded,
                });
                if !database.expanded {
                    continue;
                }
                entries.push(SidebarEntry {
                    kind: SidebarEntryKind::Folder,
                    connection_index,
                    database_name: Some(database.name.clone()),
                    table_name: None,
                    depth: 2,
                    label: format!("tables {}", database.tables.len()),
                    expanded: database.tables_expanded,
                });
                if !database.tables_expanded {
                    continue;
                }
                for table in &database.tables {
                    entries.push(SidebarEntry {
                        kind: SidebarEntryKind::Table,
                        connection_index,
                        database_name: Some(database.name.clone()),
                        table_name: Some(table.name.clone()),
                        depth: 3,
                        label: table.name.clone(),
                        expanded: false,
                    });
                }
            }
        }
        entries
    }

    fn sync_sidebar_context(&mut self) {
        let entries = self.sidebar_entries();
        if let Some(entry) = entries.get(self.sidebar_selected) {
            self.active_connection = entry.connection_index;
            self.status = match entry.kind {
                SidebarEntryKind::Connection => format!("Focused connection {}", entry.label),
                SidebarEntryKind::Database => format!("Focused database {}", entry.label),
                SidebarEntryKind::Folder => format!("Focused {}", entry.label),
                SidebarEntryKind::Table => format!("Focused table {}", entry.label),
            };
        }
    }

    fn expand_sidebar_entry(&mut self, entry: &SidebarEntry) -> Result<()> {
        self.active_connection = entry.connection_index;
        match entry.kind {
            SidebarEntryKind::Connection => {
                self.connections[entry.connection_index].expanded = true
            }
            SidebarEntryKind::Database => {
                if let Some(database) = self.database_mut(
                    entry.connection_index,
                    entry.database_name.as_deref().unwrap(),
                ) {
                    database.expanded = true;
                }
            }
            SidebarEntryKind::Folder => {
                if let Some(database) = self.database_mut(
                    entry.connection_index,
                    entry.database_name.as_deref().unwrap(),
                ) {
                    database.tables_expanded = true;
                }
            }
            SidebarEntryKind::Table => self.activate_sidebar_entry(entry)?,
        }
        Ok(())
    }

    fn collapse_sidebar_entry(&mut self, entry: &SidebarEntry) {
        match entry.kind {
            SidebarEntryKind::Connection => {
                self.connections[entry.connection_index].expanded = false
            }
            SidebarEntryKind::Database => {
                if let Some(database) = self.database_mut(
                    entry.connection_index,
                    entry.database_name.as_deref().unwrap(),
                ) {
                    database.expanded = false;
                }
            }
            SidebarEntryKind::Folder => {
                if let Some(database) = self.database_mut(
                    entry.connection_index,
                    entry.database_name.as_deref().unwrap(),
                ) {
                    database.tables_expanded = false;
                }
            }
            SidebarEntryKind::Table => {}
        }
    }

    fn activate_sidebar_entry(&mut self, entry: &SidebarEntry) -> Result<()> {
        self.active_connection = entry.connection_index;
        match entry.kind {
            SidebarEntryKind::Connection => {
                self.connections[entry.connection_index].expanded =
                    !self.connections[entry.connection_index].expanded;
            }
            SidebarEntryKind::Database => {
                if let Some(database) = self.database_mut(
                    entry.connection_index,
                    entry.database_name.as_deref().unwrap(),
                ) {
                    database.expanded = !database.expanded;
                }
            }
            SidebarEntryKind::Folder => {
                if let Some(database) = self.database_mut(
                    entry.connection_index,
                    entry.database_name.as_deref().unwrap(),
                ) {
                    database.tables_expanded = !database.tables_expanded;
                }
            }
            SidebarEntryKind::Table => {
                self.open_table_tab(
                    entry.connection_index,
                    entry.database_name.as_deref().unwrap(),
                    entry.table_name.as_deref().unwrap(),
                )?;
            }
        }
        Ok(())
    }

    fn open_table_tab(
        &mut self,
        connection_index: usize,
        database: &str,
        table: &str,
    ) -> Result<()> {
        self.active_connection = connection_index;
        if let Some(connection) = self.connections.get_mut(connection_index) {
            if let Some(position) = connection.tabs.iter().position(|tab| matches!(tab, TabState::Table(existing) if existing.database == database && existing.table == table)) {
                connection.active_tab = position;
                self.focus = Focus::Content;
                self.content_focus = ContentFocus::Table;
                self.status = format!("Focused table {database}.{table}");
                return Ok(());
            }
            let schema = connection
                .schema
                .find_table(database, table)
                .cloned()
                .ok_or_else(|| anyhow!("table {database}.{table} not found"))?;
            let mut table_tab = TableTabState {
                database: database.into(),
                table: table.into(),
                title: table.into(),
                columns: schema.columns.clone(),
                rows: Vec::new(),
                page: 0,
                page_size: 100,
                selected_row: 0,
                selected_col: 0,
                scroll_row: 0,
                scroll_col: 0,
                viewport_rows: 16,
                total_loaded: 0,
                total_rows: 0,
                total_pages: 0,
                can_edit: schema.has_rowid
                    || schema.columns.iter().any(|column| column.pk_position > 0),
                last_message: "Loading table".into(),
            };
            load_table_page(&connection.conn, &schema, &mut table_tab)?;
            connection.tabs.push(TabState::Table(table_tab));
            connection.active_tab = connection.tabs.len() - 1;
        }
        self.focus = Focus::Content;
        self.content_focus = ContentFocus::Table;
        self.status = format!("Opened table {database}.{table}");
        Ok(())
    }

    fn execute_query_tab(&mut self, connection_index: usize) -> Result<()> {
        let Some(connection) = self.connections.get_mut(connection_index) else {
            return Ok(());
        };
        let active_index = connection.active_tab;
        let statement = match &mut connection.tabs[active_index] {
            TabState::Query(query) => query.editor.current_statement(),
            TabState::Table(_) => return Ok(()),
        };
        if statement.trim().is_empty() {
            self.status = "Current statement is empty.".into();
            return Ok(());
        }

        let result = execute_sql(&connection.conn, &statement);
        match &mut connection.tabs[active_index] {
            TabState::Query(query) => {
                query.history.push(statement.clone());
                query.history_index = None;
                match result {
                    Ok(outcome) => {
                        query.result = outcome;
                        query.last_message = query.result.message.clone();
                        query.editor.completion.visible = false;
                        query.editor.mode = EditorMode::Normal;
                        self.status = query.result.message.clone();
                        if !connection.path.as_os_str().is_empty() {
                            self.refresh_schema(connection_index)?;
                        }
                    }
                    Err(error) => {
                        query.result.message = format!("Error: {error:#}");
                        query.last_message = query.result.message.clone();
                        self.status = query.result.message.clone();
                    }
                }
            }
            TabState::Table(_) => {}
        }
        Ok(())
    }

    fn refresh_completion(&mut self, connection_index: usize) {
        let Some(connection) = self.connections.get(connection_index) else {
            return;
        };
        let active_tab = connection.active_tab;
        let suggestions = match connection.tabs.get(active_tab) {
            Some(TabState::Query(query)) => collect_completions(&connection.schema, &query.editor),
            _ => Vec::new(),
        };
        if let Some(TabState::Query(query)) =
            self.connections[connection_index].tabs.get_mut(active_tab)
        {
            query.editor.completion.items = suggestions;
            query.editor.completion.selected = 0;
            query.editor.completion.visible = !query.editor.completion.items.is_empty();
            let (start, end) = query.editor.current_token_bounds();
            query.editor.completion.token_start = start;
            query.editor.completion.token_end = end;
        }
    }

    fn refresh_schema(&mut self, connection_index: usize) -> Result<()> {
        let active_table = self.connections[connection_index]
            .tabs
            .get(self.connections[connection_index].active_tab)
            .and_then(|tab| match tab {
                TabState::Table(table) => Some((table.database.clone(), table.table.clone())),
                TabState::Query(_) => None,
            });
        let schema = introspect_schema(&self.connections[connection_index].conn)?;
        self.connections[connection_index].schema = schema;
        if let Some((database, table)) = active_table {
            if let Some(tab_index) = self.connections[connection_index]
                .tabs
                .iter()
                .position(|tab| matches!(tab, TabState::Table(existing) if existing.database == database && existing.table == table))
            {
                self.reload_table(connection_index, tab_index)?;
            }
        }
        Ok(())
    }

    fn reload_table(&mut self, connection_index: usize, tab_index: usize) -> Result<()> {
        let schema = {
            let connection = &self.connections[connection_index];
            let TabState::Table(table) = &connection.tabs[tab_index] else {
                return Ok(());
            };
            connection
                .schema
                .find_table(&table.database, &table.table)
                .cloned()
                .ok_or_else(|| anyhow!("missing schema for {}.{}", table.database, table.table))?
        };
        let connection = &mut self.connections[connection_index];
        let TabState::Table(table) = &mut connection.tabs[tab_index] else {
            return Ok(());
        };
        table.columns = schema.columns.clone();
        table.can_edit =
            schema.has_rowid || schema.columns.iter().any(|column| column.pk_position > 0);
        load_table_page(&connection.conn, &schema, table)?;
        self.status = format!("Reloaded {}.{}", table.database, table.table);
        Ok(())
    }

    fn start_cell_edit(&mut self, connection_index: usize, tab_index: usize) -> Result<()> {
        let Some(TabState::Table(table)) = self.connections[connection_index].tabs.get(tab_index)
        else {
            return Ok(());
        };
        if !table.can_edit || table.rows.is_empty() {
            self.status = "This table is not editable or has no loaded rows.".into();
            return Ok(());
        }
        let current_value = table.rows[table.selected_row]
            .cells
            .get(table.selected_col)
            .cloned()
            .unwrap_or_default();
        self.modal = Some(Modal::EditCell(EditCellModal {
            connection_index,
            tab_index,
            row_index: table.selected_row,
            col_index: table.selected_col,
            input: current_value,
        }));
        Ok(())
    }

    fn active_connection_index(&self) -> Option<usize> {
        if self.connections.is_empty() {
            None
        } else {
            Some(self.active_connection.min(self.connections.len() - 1))
        }
    }

    fn active_connection(&self) -> Option<&ConnectionState> {
        self.active_connection_index()
            .and_then(|index| self.connections.get(index))
    }

    fn active_connection_mut(&mut self) -> Option<&mut ConnectionState> {
        let index = self.active_connection_index()?;
        self.connections.get_mut(index)
    }

    fn active_tab(&self) -> Option<&TabState> {
        let connection = self.active_connection()?;
        connection.tabs.get(connection.active_tab)
    }

    fn database_mut(
        &mut self,
        connection_index: usize,
        database_name: &str,
    ) -> Option<&mut DatabaseSchema> {
        self.connections
            .get_mut(connection_index)?
            .schema
            .databases
            .iter_mut()
            .find(|database| database.name == database_name)
    }

    fn focus_style(&self, focus: Focus) -> Style {
        if self.focus == focus {
            Style::default().fg(Color::LightCyan)
        } else {
            Style::default().fg(Color::Gray)
        }
    }
}

impl OpenConnectionModal {
    fn new(root: &Path) -> Self {
        let candidates = collect_file_candidates(root);
        let filtered = candidates.iter().take(64).cloned().collect::<Vec<_>>();
        Self {
            mode: PickerMode::Path,
            root_display: display_picker_root(root),
            root_path: root.to_path_buf(),
            input: String::new(),
            candidates,
            filtered,
            selected: 0,
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> ModalCommand {
        match key.code {
            KeyCode::Esc => ModalCommand::Close,
            KeyCode::Tab => {
                self.mode = if self.mode == PickerMode::Path {
                    PickerMode::Fuzzy
                } else {
                    PickerMode::Path
                };
                self.refresh();
                ModalCommand::Keep
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.filtered.is_empty() {
                    self.selected = min(self.selected + 1, self.filtered.len() - 1);
                }
                ModalCommand::Keep
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                ModalCommand::Keep
            }
            KeyCode::Backspace => {
                self.input.pop();
                self.refresh();
                ModalCommand::Keep
            }
            KeyCode::Enter => {
                let path = if self.mode == PickerMode::Path {
                    let selected = self.filtered.get(self.selected).cloned();
                    if let Some(path) = selected {
                        if path.is_dir() {
                            self.input = path_to_input(&path);
                            self.refresh();
                            return ModalCommand::Keep;
                        }
                        path
                    } else {
                        let expanded = resolve_input_path(&self.root_path, &self.input);
                        if expanded.is_dir() {
                            self.input = path_to_input(&expanded);
                            self.refresh();
                            return ModalCommand::Keep;
                        }
                        expanded
                    }
                } else {
                    let selected = self
                        .filtered
                        .get(self.selected)
                        .cloned()
                        .unwrap_or_else(|| resolve_input_path(&self.root_path, &self.input));
                    if selected.is_dir() {
                        return ModalCommand::Keep;
                    }
                    selected
                };
                ModalCommand::OpenConnection(path)
            }
            KeyCode::Char(c)
                if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
            {
                self.input.push(c);
                self.refresh();
                ModalCommand::Keep
            }
            _ => ModalCommand::Keep,
        }
    }

    fn refresh(&mut self) {
        if self.mode == PickerMode::Path {
            self.filtered = collect_path_matches(&self.root_path, &self.input);
            self.selected = 0;
            return;
        }
        if self.input.is_empty() {
            self.filtered = self.candidates.iter().take(128).cloned().collect();
            self.selected = 0;
            return;
        }
        let pattern = Pattern::parse(&self.input, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let mut path_buf = Vec::new();
        let mut name_buf = Vec::new();
        let mut scored = self
            .candidates
            .iter()
            .filter_map(|path| {
                let display = path.display().to_string();
                let path_score =
                    pattern.score(Utf32Str::new(&display, &mut path_buf), &mut matcher)?;
                let name_score = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| {
                        pattern.score(Utf32Str::new(name, &mut name_buf), &mut matcher)
                    })
                    .unwrap_or(0);
                let score = path_score + name_score * 2 + (sqliteish_path_score(path) as u32 * 100);
                Some((score, path.clone()))
            })
            .collect::<Vec<_>>();
        scored.sort_by(|(left_score, left_path), (right_score, right_path)| {
            right_score
                .cmp(left_score)
                .then_with(|| left_path.cmp(right_path))
        });
        self.filtered = scored.into_iter().take(128).map(|(_, path)| path).collect();
        self.selected = 0;
    }
}

impl EditCellModal {
    fn handle_key(&mut self, key: KeyEvent) -> ModalCommand {
        match key.code {
            KeyCode::Esc => ModalCommand::Close,
            KeyCode::Backspace => {
                self.input.pop();
                ModalCommand::Keep
            }
            KeyCode::Enter => ModalCommand::CommitEdit {
                connection_index: self.connection_index,
                tab_index: self.tab_index,
                row_index: self.row_index,
                col_index: self.col_index,
                input: self.input.clone(),
            },
            KeyCode::Char(c)
                if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
            {
                self.input.push(c);
                ModalCommand::Keep
            }
            _ => ModalCommand::Keep,
        }
    }
}

impl App {
    fn open_connection(&mut self, path: PathBuf) -> Result<()> {
        if path.as_os_str().is_empty() {
            self.status = "Enter a path or pick a file.".into();
            return Ok(());
        }
        if !path.exists() {
            return Err(anyhow!("{} does not exist", path.display()));
        }
        if path.is_dir() {
            return Err(anyhow!("{} is a directory", path.display()));
        }
        let conn = Connection::open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let schema = introspect_schema(&conn)?;
        let display_name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        self.connections.push(ConnectionState {
            path,
            display_name,
            conn,
            schema,
            expanded: true,
            tabs: vec![TabState::Query(QueryTabState {
                title: "Query 1".into(),
                editor: EditorState::default(),
                result: QueryResultView::default(),
                history: Vec::new(),
                history_index: None,
                last_message: "Ready".into(),
            })],
            active_tab: 0,
            next_query_id: 2,
        });
        self.active_connection = self.connections.len() - 1;
        self.sidebar_selected = self
            .sidebar_entries()
            .iter()
            .position(|entry| {
                entry.kind == SidebarEntryKind::Connection
                    && entry.connection_index == self.active_connection
            })
            .unwrap_or(0);
        self.focus = Focus::Sidebar;
        self.status = format!(
            "Opened {}",
            self.connections[self.active_connection].display_name
        );
        Ok(())
    }

    fn commit_cell_edit(
        &mut self,
        connection_index: usize,
        tab_index: usize,
        row_index: usize,
        col_index: usize,
        input: String,
    ) -> Result<()> {
        let schema = {
            let connection = &self.connections[connection_index];
            let TabState::Table(table) = &connection.tabs[tab_index] else {
                return Ok(());
            };
            connection
                .schema
                .find_table(&table.database, &table.table)
                .cloned()
                .ok_or_else(|| anyhow!("table schema not found"))?
        };

        let (table_name, database_name, column_name, row_identity) = {
            let connection = &self.connections[connection_index];
            let TabState::Table(table) = &connection.tabs[tab_index] else {
                return Ok(());
            };
            let row = table
                .rows
                .get(row_index)
                .ok_or_else(|| anyhow!("row out of bounds"))?;
            let column = table
                .columns
                .get(col_index)
                .ok_or_else(|| anyhow!("column out of bounds"))?;
            (
                table.table.clone(),
                table.database.clone(),
                column.name.clone(),
                (row.rowid, row.pk_values.clone()),
            )
        };

        let new_value = parse_input_value(&schema.columns[col_index], &input);
        let qualified_table = format!(
            "{}.{}",
            quote_ident(&database_name),
            quote_ident(&table_name)
        );
        let sql = if let Some(rowid) = row_identity.0 {
            let sql = format!(
                "UPDATE {qualified_table} SET {} = ?1 WHERE rowid = ?2",
                quote_ident(&column_name)
            );
            let rowid_value = Value::Integer(rowid);
            let params: [&dyn ToSql; 2] = [&new_value, &rowid_value];
            self.connections[connection_index]
                .conn
                .execute(&sql, params)?;
            sql
        } else {
            let pk_columns = schema
                .columns
                .iter()
                .filter(|column| column.pk_position > 0)
                .collect::<Vec<_>>();
            if pk_columns.is_empty() {
                return Err(anyhow!("table has no rowid or primary key"));
            }
            let where_clause = pk_columns
                .iter()
                .enumerate()
                .map(|(index, column)| format!("{} = ?{}", quote_ident(&column.name), index + 2))
                .collect::<Vec<_>>()
                .join(" AND ");
            let sql = format!(
                "UPDATE {qualified_table} SET {} = ?1 WHERE {where_clause}",
                quote_ident(&column_name)
            );
            let mut values = vec![new_value];
            values.extend(row_identity.1);
            let params = values
                .iter()
                .map(|value| value as &dyn ToSql)
                .collect::<Vec<_>>();
            self.connections[connection_index]
                .conn
                .execute(&sql, params.as_slice())?;
            sql
        };
        self.reload_table(connection_index, tab_index)?;
        self.status = format!("Updated {database_name}.{table_name}.{}", column_name);
        if let Some(TabState::Table(table)) =
            self.connections[connection_index].tabs.get_mut(tab_index)
        {
            table.last_message = format!("Saved value using {sql}");
        }
        Ok(())
    }
}

impl Default for EditorState {
    fn default() -> Self {
        Self {
            lines: vec![String::new()],
            cursor_row: 0,
            cursor_col: 0,
            scroll_row: 0,
            scroll_col: 0,
            mode: EditorMode::Insert,
            completion: CompletionPopup::default(),
        }
    }
}

impl Default for CompletionPopup {
    fn default() -> Self {
        Self {
            visible: false,
            selected: 0,
            items: Vec::new(),
            token_start: 0,
            token_end: 0,
        }
    }
}

impl Default for QueryResultView {
    fn default() -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
            selected_row: 0,
            selected_col: 0,
            scroll_row: 0,
            scroll_col: 0,
            message: "No query results yet".into(),
        }
    }
}

impl TabState {
    fn title(&self) -> &str {
        match self {
            TabState::Table(table) => &table.title,
            TabState::Query(query) => &query.title,
        }
    }
}

impl SchemaCache {
    fn find_table(&self, database: &str, table: &str) -> Option<&TableSchema> {
        self.databases
            .iter()
            .find(|item| item.name == database)
            .and_then(|database| database.tables.iter().find(|item| item.name == table))
    }

    fn all_table_names(&self) -> Vec<String> {
        self.databases
            .iter()
            .flat_map(|database| {
                database
                    .tables
                    .iter()
                    .map(move |table| format!("{}.{}", database.name, table.name))
            })
            .collect()
    }

    fn all_column_names(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        for database in &self.databases {
            for table in &database.tables {
                for column in &table.columns {
                    seen.insert(column.name.clone());
                }
            }
        }
        seen.into_iter().collect()
    }
}

impl EditorState {
    fn from_text(text: String) -> Self {
        let mut editor = Self {
            lines: text.split('\n').map(|line| line.to_string()).collect(),
            ..Self::default()
        };
        if editor.lines.is_empty() {
            editor.lines.push(String::new());
        }
        editor.cursor_row = editor.lines.len() - 1;
        editor.cursor_col = editor.lines[editor.cursor_row].chars().count();
        editor
    }

    fn text(&self) -> String {
        self.lines.join("\n")
    }

    fn move_up(&mut self) {
        self.cursor_row = self.cursor_row.saturating_sub(1);
        self.cursor_col = min(self.cursor_col, self.lines[self.cursor_row].chars().count());
        self.ensure_cursor_visible();
    }

    fn move_down(&mut self) {
        self.cursor_row = min(self.cursor_row + 1, self.lines.len().saturating_sub(1));
        self.cursor_col = min(self.cursor_col, self.lines[self.cursor_row].chars().count());
        self.ensure_cursor_visible();
    }

    fn move_left(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.cursor_col = self.lines[self.cursor_row].chars().count();
        }
        self.ensure_cursor_visible();
    }

    fn move_right(&mut self) {
        let line_len = self.lines[self.cursor_row].chars().count();
        if self.cursor_col < line_len {
            self.cursor_col += 1;
        } else if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.cursor_col = 0;
        }
        self.ensure_cursor_visible();
    }

    fn move_line_start(&mut self) {
        self.cursor_col = 0;
        self.ensure_cursor_visible();
    }

    fn move_line_end(&mut self) {
        self.cursor_col = self.lines[self.cursor_row].chars().count();
        self.ensure_cursor_visible();
    }

    fn insert_char(&mut self, c: char) {
        let byte = char_to_byte_index(&self.lines[self.cursor_row], self.cursor_col);
        self.lines[self.cursor_row].insert(byte, c);
        self.cursor_col += 1;
        self.ensure_cursor_visible();
    }

    fn insert_str(&mut self, text: &str) {
        for c in text.chars() {
            self.insert_char(c);
        }
    }

    fn backspace(&mut self) {
        if self.cursor_col > 0 {
            let start = char_to_byte_index(&self.lines[self.cursor_row], self.cursor_col - 1);
            let end = char_to_byte_index(&self.lines[self.cursor_row], self.cursor_col);
            self.lines[self.cursor_row].replace_range(start..end, "");
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            let current = self.lines.remove(self.cursor_row);
            self.cursor_row -= 1;
            self.cursor_col = self.lines[self.cursor_row].chars().count();
            self.lines[self.cursor_row].push_str(&current);
        }
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.ensure_cursor_visible();
    }

    fn delete(&mut self) {
        let line_len = self.lines[self.cursor_row].chars().count();
        if self.cursor_col < line_len {
            let start = char_to_byte_index(&self.lines[self.cursor_row], self.cursor_col);
            let end = char_to_byte_index(&self.lines[self.cursor_row], self.cursor_col + 1);
            self.lines[self.cursor_row].replace_range(start..end, "");
        } else if self.cursor_row + 1 < self.lines.len() {
            let next = self.lines.remove(self.cursor_row + 1);
            self.lines[self.cursor_row].push_str(&next);
        }
        self.ensure_cursor_visible();
    }

    fn insert_newline(&mut self) {
        let byte = char_to_byte_index(&self.lines[self.cursor_row], self.cursor_col);
        let tail = self.lines[self.cursor_row].split_off(byte);
        self.cursor_row += 1;
        self.cursor_col = 0;
        self.lines.insert(self.cursor_row, tail);
        self.ensure_cursor_visible();
    }

    fn ensure_cursor_visible(&mut self) {
        if self.cursor_row < self.scroll_row {
            self.scroll_row = self.cursor_row;
        } else if self.cursor_row > self.scroll_row + 16 {
            self.scroll_row = self.cursor_row.saturating_sub(16);
        }
        if self.cursor_col < self.scroll_col {
            self.scroll_col = self.cursor_col;
        } else if self.cursor_col > self.scroll_col + 60 {
            self.scroll_col = self.cursor_col.saturating_sub(60);
        }
    }

    fn cursor_offset(&self) -> usize {
        let prefix = self.lines[..self.cursor_row]
            .iter()
            .map(|line| line.len() + 1)
            .sum::<usize>();
        prefix + char_to_byte_index(&self.lines[self.cursor_row], self.cursor_col)
    }

    fn current_statement(&self) -> String {
        let text = self.text();
        let offset = self.cursor_offset();
        let bytes = text.as_bytes();
        let mut start = 0;
        for index in (0..offset).rev() {
            if bytes[index] == b';' {
                start = index + 1;
                break;
            }
        }
        let mut end = text.len();
        for (index, byte) in bytes.iter().enumerate().skip(offset) {
            if *byte == b';' {
                end = index;
                break;
            }
        }
        text[start..end].trim().to_string()
    }

    fn current_token_bounds(&self) -> (usize, usize) {
        let line = &self.lines[self.cursor_row];
        let chars = line.chars().collect::<Vec<_>>();
        let mut start = self.cursor_col;
        while start > 0 && is_identifier_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = self.cursor_col;
        while end < chars.len() && is_identifier_char(chars[end]) {
            end += 1;
        }
        (start, end)
    }

    fn current_token(&self) -> String {
        let (start, end) = self.current_token_bounds();
        self.lines[self.cursor_row]
            .chars()
            .skip(start)
            .take(end.saturating_sub(start))
            .collect()
    }

    fn apply_completion(&mut self) {
        if !self.completion.visible || self.completion.items.is_empty() {
            return;
        }
        let item = self.completion.items[self.completion.selected].clone();
        let (start, end) = (self.completion.token_start, self.completion.token_end);
        let line = &mut self.lines[self.cursor_row];
        let start_byte = char_to_byte_index(line, start);
        let end_byte = char_to_byte_index(line, end);
        line.replace_range(start_byte..end_byte, &item.insert_text);
        self.cursor_col = start + item.insert_text.chars().count();
        self.completion.visible = false;
        self.ensure_cursor_visible();
    }
}

fn introspect_schema(conn: &Connection) -> Result<SchemaCache> {
    let mut statement = conn.prepare("PRAGMA database_list")?;
    let databases = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut schemas = Vec::new();
    for (database_name, _) in databases {
        let sql = format!(
            "SELECT name, COALESCE(sql, '') FROM {}.sqlite_master WHERE type = 'table' ORDER BY name COLLATE NOCASE",
            quote_ident(&database_name)
        );
        let mut statement = conn.prepare(&sql)?;
        let table_rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut tables = Vec::new();
        for (table_name, table_sql) in table_rows {
            let pragma_sql = format!(
                "PRAGMA {}.table_info({})",
                quote_ident(&database_name),
                quote_string(&table_name)
            );
            let mut pragma = conn.prepare(&pragma_sql)?;
            let columns = pragma
                .query_map([], |row| {
                    Ok(ColumnSchema {
                        name: row.get(1)?,
                        declared_type: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        pk_position: row.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            tables.push(TableSchema {
                database: database_name.clone(),
                name: table_name,
                columns,
                has_rowid: !table_sql.to_ascii_uppercase().contains("WITHOUT ROWID"),
            });
        }
        schemas.push(DatabaseSchema {
            name: database_name,
            expanded: true,
            tables_expanded: true,
            tables,
        });
    }
    Ok(SchemaCache { databases: schemas })
}

fn load_table_page(
    conn: &Connection,
    schema: &TableSchema,
    table: &mut TableTabState,
) -> Result<()> {
    let qualified_table = format!(
        "{}.{}",
        quote_ident(&schema.database),
        quote_ident(&schema.name)
    );
    let count_sql = format!("SELECT COUNT(*) FROM {qualified_table}");
    table.total_rows = conn.query_row(&count_sql, [], |row| row.get::<_, i64>(0))? as usize;
    table.total_pages = if table.total_rows == 0 {
        0
    } else {
        table.total_rows.div_ceil(table.page_size)
    };
    if table.total_pages > 0 {
        table.page = table.page.min(table.total_pages - 1);
    } else {
        table.page = 0;
    }
    let offset = table.page * table.page_size;
    let sql = if schema.has_rowid {
        format!(
            "SELECT rowid AS __rowid__, * FROM {qualified_table} LIMIT {} OFFSET {}",
            table.page_size, offset
        )
    } else {
        format!(
            "SELECT * FROM {qualified_table} LIMIT {} OFFSET {}",
            table.page_size, offset
        )
    };
    let mut statement = conn.prepare(&sql)?;
    let column_names = statement
        .column_names()
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    let pk_indexes = schema
        .columns
        .iter()
        .enumerate()
        .filter(|(_, column)| column.pk_position > 0)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();

    let rows = statement
        .query_map([], |row| {
            let mut cells = Vec::new();
            let mut rowid = None;
            let start = if schema.has_rowid { 1 } else { 0 };
            if schema.has_rowid {
                rowid = row.get(0).ok();
            }
            for index in start..column_names.len() {
                cells.push(value_to_display(row.get_ref(index)?));
            }
            let mut pk_values = Vec::new();
            for pk_index in &pk_indexes {
                let actual_index = pk_index + start;
                pk_values.push(value_ref_to_owned(row.get_ref(actual_index)?));
            }
            Ok(RowData {
                cells,
                rowid,
                pk_values,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    table.rows = rows;
    table.total_loaded = table.rows.len();
    table.selected_row = table.selected_row.min(table.rows.len().saturating_sub(1));
    table.selected_col = table
        .selected_col
        .min(table.columns.len().saturating_sub(1));
    table.scroll_row = table.scroll_row.min(table.selected_row);
    table.scroll_col = table.scroll_col.min(table.selected_col);
    table.last_message = format!(
        "Loaded {} row(s) on page {}/{}",
        table.total_loaded,
        table.page + 1,
        table.total_pages.max(1)
    );
    Ok(())
}

fn execute_sql(conn: &Connection, statement: &str) -> Result<QueryResultView> {
    let kind = classify_statement(statement);
    match kind {
        QueryKind::Read => {
            let mut prepared = conn.prepare(statement)?;
            let columns = prepared
                .column_names()
                .iter()
                .map(|name| (*name).to_string())
                .collect::<Vec<_>>();
            let column_count = prepared.column_count();
            let rows = prepared
                .query_map([], |row| {
                    let mut cells = Vec::new();
                    for index in 0..column_count {
                        cells.push(value_to_display(row.get_ref(index)?));
                    }
                    Ok(cells)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(QueryResultView {
                columns,
                message: format!("Query returned {} row(s)", rows.len()),
                rows,
                ..QueryResultView::default()
            })
        }
        QueryKind::Write => {
            let changes_before = conn.total_changes();
            conn.execute_batch(statement)?;
            let changes_after = conn.total_changes();
            Ok(QueryResultView {
                columns: vec!["status".into(), "changes".into()],
                rows: vec![vec![
                    "ok".into(),
                    (changes_after - changes_before).to_string(),
                ]],
                message: format!(
                    "Statement applied {} change(s)",
                    changes_after - changes_before
                ),
                ..QueryResultView::default()
            })
        }
    }
}

fn classify_statement(statement: &str) -> QueryKind {
    let trimmed = statement.trim_start();
    let upper = trimmed
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    match upper.as_str() {
        "SELECT" | "WITH" | "PRAGMA" | "EXPLAIN" => QueryKind::Read,
        _ => QueryKind::Write,
    }
}

fn collect_completions(schema: &SchemaCache, editor: &EditorState) -> Vec<CompletionItem> {
    let line = &editor.lines[editor.cursor_row];
    let token = editor.current_token();
    let token_lower = token.to_ascii_lowercase();
    let before_cursor = line.chars().take(editor.cursor_col).collect::<String>();
    let current_statement = editor.current_statement();
    let aliases = extract_aliases(&current_statement);
    let context = infer_completion_context(&before_cursor);
    let mut items = Vec::new();

    for keyword in KEYWORDS {
        if token_lower.is_empty() || keyword.to_ascii_lowercase().starts_with(&token_lower) {
            items.push(CompletionItem {
                label: (*keyword).into(),
                insert_text: (*keyword).into(),
                detail: "keyword".into(),
                kind: CompletionKind::Keyword,
            });
        }
    }

    for function in SQLITE_FUNCTIONS {
        if token_lower.is_empty() || function.starts_with(&token_lower) {
            items.push(CompletionItem {
                label: (*function).into(),
                insert_text: format!("{function}()"),
                detail: "sqlite function".into(),
                kind: CompletionKind::Function,
            });
        }
    }

    for (label, body) in SNIPPETS {
        if token_lower.is_empty() || label.starts_with(&token_lower) {
            items.push(CompletionItem {
                label: (*label).into(),
                insert_text: (*body).into(),
                detail: "snippet".into(),
                kind: CompletionKind::Snippet,
            });
        }
    }

    if let Some((alias, prefix)) = token.rsplit_once('.') {
        if let Some(table_name) = aliases.get(alias) {
            for table in schema
                .databases
                .iter()
                .flat_map(|database| &database.tables)
            {
                if table.name == *table_name
                    || format!("{}.{}", table.database, table.name) == *table_name
                {
                    for column in &table.columns {
                        if prefix.is_empty()
                            || column
                                .name
                                .to_ascii_lowercase()
                                .starts_with(&prefix.to_ascii_lowercase())
                        {
                            items.push(CompletionItem {
                                label: column.name.clone(),
                                insert_text: column.name.clone(),
                                detail: format!("{}.{}", table.database, table.name),
                                kind: CompletionKind::Column,
                            });
                        }
                    }
                }
            }
        }
    } else {
        if matches!(
            context.as_deref(),
            Some("FROM") | Some("JOIN") | Some("UPDATE") | Some("INTO")
        ) {
            for table_name in schema.all_table_names() {
                if token_lower.is_empty() || table_name.to_ascii_lowercase().contains(&token_lower)
                {
                    items.push(CompletionItem {
                        label: table_name.clone(),
                        insert_text: table_name,
                        detail: "table".into(),
                        kind: CompletionKind::Table,
                    });
                }
            }
        } else {
            for column_name in schema.all_column_names() {
                if token_lower.is_empty()
                    || column_name.to_ascii_lowercase().starts_with(&token_lower)
                {
                    items.push(CompletionItem {
                        label: column_name.clone(),
                        insert_text: column_name,
                        detail: "column".into(),
                        kind: CompletionKind::Column,
                    });
                }
            }
            for table_name in schema.all_table_names() {
                if token_lower.is_empty() || table_name.to_ascii_lowercase().contains(&token_lower)
                {
                    items.push(CompletionItem {
                        label: table_name.clone(),
                        insert_text: table_name,
                        detail: "table".into(),
                        kind: CompletionKind::Table,
                    });
                }
            }
        }
    }

    dedupe_completion_items(items)
}

fn extract_aliases(statement: &str) -> HashMap<String, String> {
    let token_strings = sql_words(statement);
    let mut aliases = HashMap::new();
    let mut index = 0;
    while index + 1 < token_strings.len() {
        let current = token_strings[index].to_ascii_uppercase();
        if current == "FROM"
            || current == "JOIN"
            || current == "UPDATE"
            || (current == "INTO"
                && index > 0
                && token_strings[index - 1].eq_ignore_ascii_case("INSERT"))
        {
            let table = token_strings[index + 1].trim_matches('"').to_string();
            let alias_index = if token_strings
                .get(index + 2)
                .map(|token| token.eq_ignore_ascii_case("AS"))
                .unwrap_or(false)
            {
                index + 3
            } else {
                index + 2
            };
            if let Some(alias) = token_strings.get(alias_index) {
                if alias.chars().all(is_identifier_char) {
                    aliases.insert(alias.trim_matches('"').to_string(), table.clone());
                }
            }
        }
        index += 1;
    }
    aliases
}

fn sql_words(statement: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in statement.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '"') {
            current.push(ch);
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn infer_completion_context(before_cursor: &str) -> Option<String> {
    let dialect = SQLiteDialect {};
    let tokens = Tokenizer::new(&dialect, before_cursor).tokenize().ok()?;
    for token in tokens.iter().rev() {
        let value = token.to_string();
        if value.chars().any(|c| c.is_alphanumeric()) {
            return Some(value.to_ascii_uppercase());
        }
    }
    None
}

fn dedupe_completion_items(items: Vec<CompletionItem>) -> Vec<CompletionItem> {
    let mut seen = BTreeSet::new();
    let mut deduped = Vec::new();
    for item in items {
        let key = format!("{}::{:?}", item.label.to_ascii_lowercase(), item.kind);
        if seen.insert(key) {
            deduped.push(item);
        }
    }
    deduped.sort_by(|left, right| {
        rank_completion_kind(left.kind)
            .cmp(&rank_completion_kind(right.kind))
            .then_with(|| {
                left.label
                    .to_ascii_lowercase()
                    .cmp(&right.label.to_ascii_lowercase())
            })
    });
    deduped
}

fn rank_completion_kind(kind: CompletionKind) -> usize {
    match kind {
        CompletionKind::Column => 0,
        CompletionKind::Table => 1,
        CompletionKind::Function => 2,
        CompletionKind::Keyword => 3,
        CompletionKind::Snippet => 4,
    }
}

fn highlight_sql_line(line: &str, scroll_col: usize) -> Vec<Span<'static>> {
    let visible = slice_from_char(line, scroll_col);
    let chars = visible.chars().collect::<Vec<_>>();
    let mut spans = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        if current == '-' && chars.get(index + 1) == Some(&'-') {
            let text = chars[index..].iter().collect::<String>();
            spans.push(Span::styled(text, Style::default().fg(Color::DarkGray)));
            break;
        }
        if current == '\'' {
            let mut end = index + 1;
            while end < chars.len() {
                if chars[end] == '\'' {
                    end += 1;
                    break;
                }
                end += 1;
            }
            spans.push(Span::styled(
                chars[index..end].iter().collect::<String>(),
                Style::default().fg(Color::LightGreen),
            ));
            index = end;
            continue;
        }
        if current.is_ascii_digit() {
            let mut end = index + 1;
            while end < chars.len() && (chars[end].is_ascii_digit() || chars[end] == '.') {
                end += 1;
            }
            spans.push(Span::styled(
                chars[index..end].iter().collect::<String>(),
                Style::default().fg(Color::LightYellow),
            ));
            index = end;
            continue;
        }
        if is_identifier_char(current) {
            let mut end = index + 1;
            while end < chars.len() && is_identifier_char(chars[end]) {
                end += 1;
            }
            let token = chars[index..end].iter().collect::<String>();
            let upper = token.to_ascii_uppercase();
            let style = if KEYWORDS.contains(&upper.as_str()) {
                Style::default()
                    .fg(Color::LightCyan)
                    .add_modifier(Modifier::BOLD)
            } else if SQLITE_FUNCTIONS.contains(&token.to_ascii_lowercase().as_str()) {
                Style::default().fg(Color::LightMagenta)
            } else {
                Style::default().fg(Color::White)
            };
            spans.push(Span::styled(token, style));
            index = end;
            continue;
        }
        spans.push(Span::styled(
            current.to_string(),
            Style::default().fg(Color::Gray),
        ));
        index += 1;
    }
    if spans.is_empty() {
        spans.push(Span::raw(""));
    }
    spans
}

fn collect_file_candidates(root: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for result in WalkBuilder::new(root)
        .hidden(false)
        .max_depth(Some(8))
        .build()
        .take(5000)
    {
        let Ok(entry) = result else {
            continue;
        };
        let path = entry.path();
        if path.is_file() {
            candidates.push(path.to_path_buf());
        }
    }
    candidates.sort_by(|left, right| {
        sqliteish_path_score(left)
            .cmp(&sqliteish_path_score(right))
            .reverse()
            .then_with(|| left.cmp(right))
    });
    candidates
}

fn collect_path_matches(root: &Path, input: &str) -> Vec<PathBuf> {
    let expanded = if input.is_empty() {
        root.to_path_buf()
    } else {
        resolve_input_path(root, input)
    };

    let (directory, prefix) = if input.ends_with('/') || expanded.is_dir() {
        (expanded, String::new())
    } else {
        let directory = expanded
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf());
        let prefix = expanded
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        (directory, prefix)
    };

    let Ok(entries) = directory.read_dir() else {
        return Vec::new();
    };
    let prefix_lower = prefix.to_ascii_lowercase();
    let mut matches = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| {
                    if prefix_lower.is_empty() {
                        true
                    } else {
                        let lowered = name.to_ascii_lowercase();
                        lowered.starts_with(&prefix_lower) || lowered.contains(&prefix_lower)
                    }
                })
                .unwrap_or(false)
        })
        .collect::<Vec<_>>();

    matches.sort_by(|left, right| compare_picker_paths(left, right));
    matches.truncate(128);
    matches
}

fn compare_picker_paths(left: &Path, right: &Path) -> Ordering {
    let left_dir = left.is_dir();
    let right_dir = right.is_dir();
    right_dir
        .cmp(&left_dir)
        .then_with(|| sqliteish_path_score(right).cmp(&sqliteish_path_score(left)))
        .then_with(|| left.cmp(right))
}

fn sqliteish_path_score(path: &Path) -> usize {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
    {
        "db" | "sqlite" | "sqlite3" => 3,
        _ => 0,
    }
}

fn path_to_input(path: &Path) -> String {
    let mut display = display_picker_path(path);
    if path.is_dir() && !display.ends_with('/') {
        display.push('/');
    }
    display
}

fn display_picker_path(path: &Path) -> String {
    if let Some(home) = env::var_os("HOME") {
        let home = PathBuf::from(home);
        if path == home {
            return "~/".into();
        }
        if let Ok(relative) = path.strip_prefix(&home) {
            return format!("~/{}", relative.display());
        }
    }
    path.display().to_string()
}

fn expand_path(input: &str) -> PathBuf {
    if input.starts_with("~/") {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home).join(input.trim_start_matches("~/"));
        }
    }
    PathBuf::from(input)
}

fn resolve_input_path(root: &Path, input: &str) -> PathBuf {
    let expanded = expand_path(input);
    if input.is_empty() || expanded.is_absolute() || input.starts_with("~/") {
        expanded
    } else {
        root.join(expanded)
    }
}

fn display_picker_root(root: &Path) -> String {
    if let Some(home) = env::var_os("HOME") {
        let home = PathBuf::from(home);
        if root == home {
            return "~/".into();
        }
        if let Ok(relative) = root.strip_prefix(&home) {
            return format!("~/{}", relative.display());
        }
    }
    root.display().to_string()
}

fn quote_ident(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn quote_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn value_to_display(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).to_string(),
        ValueRef::Blob(bytes) => format_blob_hex(bytes),
    }
}

fn value_ref_to_owned(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::Integer(number),
        ValueRef::Real(number) => Value::Real(number),
        ValueRef::Text(bytes) => Value::Text(String::from_utf8_lossy(bytes).to_string()),
        ValueRef::Blob(bytes) => Value::Blob(bytes.to_vec()),
    }
}

fn parse_input_value(column: &ColumnSchema, input: &str) -> Value {
    if input.eq_ignore_ascii_case("NULL") {
        return Value::Null;
    }
    let ty = column.declared_type.to_ascii_uppercase();
    if ty.contains("INT") {
        if let Ok(value) = input.parse::<i64>() {
            return Value::Integer(value);
        }
    }
    if ty.contains("REAL") || ty.contains("FLOA") || ty.contains("DOUB") {
        if let Ok(value) = input.parse::<f64>() {
            return Value::Real(value);
        }
    }
    Value::Text(input.to_string())
}

fn visible_columns<'a>(
    columns: &'a [ColumnSchema],
    rows: &[RowData],
    scroll_col: usize,
    max_width: usize,
) -> Vec<(usize, usize, &'a ColumnSchema)> {
    let available = max_width.max(10);
    let min_width = 10usize;
    let mut remaining = available;
    let mut visible_indexes = Vec::new();
    for (index, _) in columns.iter().enumerate().skip(scroll_col) {
        if !visible_indexes.is_empty() && remaining < min_width + 1 {
            break;
        }
        visible_indexes.push(index);
        remaining = remaining.saturating_sub(min_width + 1);
    }

    let mut visible = Vec::new();
    let mut desired = Vec::new();
    for index in visible_indexes.iter().copied() {
        let column = &columns[index];
        let content_width = rows
            .iter()
            .filter_map(|row| row.cells.get(index))
            .map(|cell| column_width(cell))
            .max()
            .unwrap_or(min_width);
        desired.push(
            column_width(&column.name)
                .max(content_width)
                .clamp(min_width, 48),
        );
    }

    let total_spacing = visible_indexes.len().saturating_sub(1);
    let target = available.saturating_sub(total_spacing);
    let desired_sum = desired.iter().sum::<usize>();
    if desired_sum < target && !desired.is_empty() {
        let extra = target - desired_sum;
        let per_col = extra / desired.len();
        let remainder = extra % desired.len();
        for (index, width) in desired.iter_mut().enumerate() {
            *width += per_col + usize::from(index < remainder);
        }
    }

    for (slot, index) in visible_indexes.into_iter().enumerate() {
        visible.push((
            index,
            desired.get(slot).copied().unwrap_or(min_width),
            &columns[index],
        ));
    }
    if visible.is_empty() && !columns.is_empty() {
        visible.push((
            scroll_col.min(columns.len() - 1),
            available.max(min_width),
            &columns[scroll_col.min(columns.len() - 1)],
        ));
    }
    visible
}

fn visible_string_columns<'a>(
    columns: &'a [String],
    rows: &[Vec<String>],
    scroll_col: usize,
    max_width: usize,
) -> Vec<(usize, usize, &'a String)> {
    let available = max_width.max(10);
    let min_width = 10usize;
    let mut remaining = available;
    let mut visible_indexes = Vec::new();
    for (index, _) in columns.iter().enumerate().skip(scroll_col) {
        if !visible_indexes.is_empty() && remaining < min_width + 1 {
            break;
        }
        visible_indexes.push(index);
        remaining = remaining.saturating_sub(min_width + 1);
    }

    let mut visible = Vec::new();
    let mut desired = Vec::new();
    for index in visible_indexes.iter().copied() {
        let content_width = rows
            .iter()
            .filter_map(|row| row.get(index))
            .map(|cell| column_width(cell))
            .max()
            .unwrap_or(min_width);
        desired.push(
            column_width(&columns[index])
                .max(content_width)
                .clamp(min_width, 48),
        );
    }

    let total_spacing = visible_indexes.len().saturating_sub(1);
    let target = available.saturating_sub(total_spacing);
    let desired_sum = desired.iter().sum::<usize>();
    if desired_sum < target && !desired.is_empty() {
        let extra = target - desired_sum;
        let per_col = extra / desired.len();
        let remainder = extra % desired.len();
        for (index, width) in desired.iter_mut().enumerate() {
            *width += per_col + usize::from(index < remainder);
        }
    }

    for (slot, index) in visible_indexes.into_iter().enumerate() {
        visible.push((
            index,
            desired.get(slot).copied().unwrap_or(min_width),
            &columns[index],
        ));
    }
    visible
}

fn column_width(value: &str) -> usize {
    value.width().clamp(10, 28)
}

fn fit_cell(value: &str, width: usize) -> String {
    let mut output = String::new();
    let mut used = 0usize;
    for ch in value.chars() {
        let w = ch.width().unwrap_or(1);
        if used + w >= width {
            output.push('~');
            return output;
        }
        output.push(ch);
        used += w;
    }
    output
}

fn format_blob_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(2 + bytes.len() * 2);
    output.push_str("0x");
    for byte in bytes {
        output.push(hex_digit(byte >> 4));
        output.push(hex_digit(byte & 0x0f));
    }
    output
}

fn hex_digit(value: u8) -> char {
    match value {
        0..=9 => (b'0' + value) as char,
        10..=15 => (b'a' + (value - 10)) as char,
        _ => unreachable!(),
    }
}

fn char_to_byte_index(value: &str, char_index: usize) -> usize {
    value
        .char_indices()
        .nth(char_index)
        .map(|(index, _)| index)
        .unwrap_or_else(|| value.len())
}

fn slice_from_char(value: &str, start: usize) -> String {
    value.chars().skip(start).collect()
}

fn slice_visible(value: &str, start: usize, end: usize) -> String {
    value
        .chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn is_identifier_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.')
}

fn move_row_down(table: &mut TableTabState) {
    if !table.rows.is_empty() {
        table.selected_row = min(table.selected_row + 1, table.rows.len() - 1);
    }
}

fn move_row_up(table: &mut TableTabState) {
    table.selected_row = table.selected_row.saturating_sub(1);
}

fn move_row_half_page_down(table: &mut TableTabState) {
    if table.rows.is_empty() {
        return;
    }
    let step = table.viewport_rows.max(1).div_ceil(2);
    table.selected_row = min(table.selected_row + step, table.rows.len() - 1);
}

fn move_row_half_page_up(table: &mut TableTabState) {
    let step = table.viewport_rows.max(1).div_ceil(2);
    table.selected_row = table.selected_row.saturating_sub(step);
}

fn move_sidebar_down(app: &mut App, entry_count: usize) {
    if entry_count > 0 {
        app.sidebar_selected = min(app.sidebar_selected + 1, entry_count - 1);
    }
}

fn move_sidebar_up(app: &mut App) {
    app.sidebar_selected = app.sidebar_selected.saturating_sub(1);
}

fn move_sidebar_half_page_down(app: &mut App, entry_count: usize) {
    if entry_count == 0 {
        return;
    }
    let step = app.sidebar_viewport_rows.max(1).div_ceil(2);
    app.sidebar_selected = min(app.sidebar_selected + step, entry_count - 1);
}

fn move_sidebar_half_page_up(app: &mut App) {
    let step = app.sidebar_viewport_rows.max(1).div_ceil(2);
    app.sidebar_selected = app.sidebar_selected.saturating_sub(step);
}

fn move_sidebar_first(app: &mut App) {
    app.sidebar_selected = 0;
}

fn move_sidebar_last(app: &mut App, entry_count: usize) {
    if entry_count > 0 {
        app.sidebar_selected = entry_count - 1;
    }
}

fn clamp_sidebar_scroll(
    entry_count: usize,
    selected: &mut usize,
    scroll: &mut usize,
    viewport_rows: usize,
) {
    if entry_count == 0 {
        *selected = 0;
        *scroll = 0;
        return;
    }
    *selected = (*selected).min(entry_count - 1);
    let viewport = viewport_rows.max(1);
    if *selected < *scroll {
        *scroll = *selected;
    } else if *selected >= *scroll + viewport {
        *scroll = selected.saturating_sub(viewport - 1);
    }
    let max_scroll = entry_count.saturating_sub(viewport);
    *scroll = (*scroll).min(max_scroll);
}

fn clamp_table_scroll(table: &mut TableTabState) {
    if table.selected_row < table.scroll_row {
        table.scroll_row = table.selected_row;
    } else if table.selected_row >= table.scroll_row + 16 {
        table.scroll_row = table.selected_row.saturating_sub(15);
    }
    if table.selected_col < table.scroll_col {
        table.scroll_col = table.selected_col;
    } else if table.selected_col >= table.scroll_col + 4 {
        table.scroll_col = table.selected_col.saturating_sub(3);
    }
}

fn move_result_down(result: &mut QueryResultView) {
    if !result.rows.is_empty() {
        result.selected_row = min(result.selected_row + 1, result.rows.len() - 1);
    }
}

fn move_result_up(result: &mut QueryResultView) {
    result.selected_row = result.selected_row.saturating_sub(1);
}

fn clamp_result_scroll(result: &mut QueryResultView) {
    if result.selected_row < result.scroll_row {
        result.scroll_row = result.selected_row;
    } else if result.selected_row >= result.scroll_row + 16 {
        result.scroll_row = result.selected_row.saturating_sub(15);
    }
    if result.selected_col < result.scroll_col {
        result.scroll_col = result.selected_col;
    } else if result.selected_col >= result.scroll_col + 4 {
        result.scroll_col = result.selected_col.saturating_sub(3);
    }
}

fn centered_rect(width_percent: u16, height_percent: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - height_percent) / 2),
            Constraint::Percentage(height_percent),
            Constraint::Percentage((100 - height_percent) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - width_percent) / 2),
            Constraint::Percentage(width_percent),
            Constraint::Percentage((100 - width_percent) / 2),
        ])
        .split(vertical[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_statement_tracks_cursor_scope() {
        let mut editor =
            EditorState::from_text("SELECT 1;\nSELECT * FROM users WHERE id = 2;".into());
        editor.cursor_row = 1;
        editor.cursor_col = 10;
        assert_eq!(
            editor.current_statement(),
            "SELECT * FROM users WHERE id = 2"
        );
    }

    #[test]
    fn completion_resolves_alias_columns() {
        let schema = SchemaCache {
            databases: vec![DatabaseSchema {
                name: "main".into(),
                expanded: true,
                tables_expanded: true,
                tables: vec![TableSchema {
                    database: "main".into(),
                    name: "users".into(),
                    columns: vec![
                        ColumnSchema {
                            name: "id".into(),
                            declared_type: "INTEGER".into(),
                            pk_position: 1,
                        },
                        ColumnSchema {
                            name: "email".into(),
                            declared_type: "TEXT".into(),
                            pk_position: 0,
                        },
                    ],
                    has_rowid: true,
                }],
            }],
        };
        let mut editor = EditorState::from_text("SELECT u.\nFROM main.users u".into());
        editor.cursor_row = 0;
        editor.cursor_col = 9;
        let suggestions = collect_completions(&schema, &editor);
        assert!(suggestions.iter().any(|item| item.label == "id"));
        assert!(suggestions.iter().any(|item| item.label == "email"));
    }

    #[test]
    fn sqlite_read_and_write_paths_work() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);\nINSERT INTO users (name) VALUES ('Ada'), ('Grace');",
        )?;
        let schema = introspect_schema(&conn)?;
        assert!(schema.find_table("main", "users").is_some());

        let mut table = TableTabState {
            database: "main".into(),
            table: "users".into(),
            title: "users".into(),
            columns: schema.find_table("main", "users").unwrap().columns.clone(),
            rows: Vec::new(),
            page: 0,
            page_size: 100,
            selected_row: 0,
            selected_col: 0,
            scroll_row: 0,
            scroll_col: 0,
            viewport_rows: 16,
            total_loaded: 0,
            total_rows: 0,
            total_pages: 0,
            can_edit: true,
            last_message: String::new(),
        };
        load_table_page(
            &conn,
            schema.find_table("main", "users").unwrap(),
            &mut table,
        )?;
        assert_eq!(table.rows.len(), 2);

        let read = execute_sql(&conn, "SELECT name FROM users ORDER BY id")?;
        assert_eq!(read.rows[0][0], "Ada");

        let write = execute_sql(&conn, "UPDATE users SET name = 'Alan' WHERE id = 1")?;
        assert!(write.message.contains("change"));
        Ok(())
    }
}
