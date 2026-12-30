mod dock;

use std::time::Instant;

use ansi_to_tui::IntoText;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    symbols::Marker,
    text::{Line, Span},
    widgets::{
        Block, BorderType, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
        canvas::{self, Canvas},
    },
};

use crate::{
    app::{App, Container, HostStatus, LogView, Modal, Panel, ProcessRow, Sample, Sort, SortBy},
    command,
    docker::ContainerStats,
    event::TopTable,
    format::{bytes, duration, rate},
    icon,
};

const ACCENT: Color = Color::Cyan;
const MUTED: Color = Color::DarkGray;
const SELECTED: Color = Color::Indexed(237);
const LINKED: Color = Color::Magenta;
const CORE_COLORS: [Color; 6] = [
    Color::Blue,
    Color::Green,
    Color::Yellow,
    Color::Magenta,
    Color::Red,
    Color::LightBlue,
];
const PID_WIDTH: u16 = 8;
const SIDE_BY_SIDE_WIDTH: u16 = 150;
const HELP: [(&str, &str); 28] = [
    ("", "General"),
    ("Tab / Shift+Tab", "move focus"),
    ("e", "expand the focused panel"),
    ("+ / -", "zoom the graphs in / out"),
    ("f", "freeze"),
    ("Esc", "clear filter / collapse / unlink"),
    ("q, Ctrl+C", "quit"),
    ("", "Lists"),
    ("↑↓ jk, PgUp PgDn, g G", "move"),
    ("/", "filter"),
    ("c m n", "sort by CPU, memory, name (again: reverse)"),
    ("", "Containers"),
    ("↑↓", "switch processes and graphs to the container"),
    ("Enter / Esc", "toggle / show the whole host"),
    ("l, →", "logs"),
    ("s", "start / stop"),
    ("r", "restart"),
    ("D", "remove"),
    ("a", "show stopped containers"),
    ("u", "sort by creation time"),
    ("", "Processes"),
    ("Enter", "show the full command"),
    ("t", "tree view"),
    ("x", "send SIGTERM"),
    ("X", "send SIGKILL"),
    ("p", "sort by PID"),
    ("u", "sort by uptime"),
    ("", "press any key to close"),
];

type Points = Vec<(f64, f64)>;

struct Series {
    name: String,
    color: Color,
    points: Points,
}

impl Series {
    fn new(name: impl Into<String>, color: Color, points: Points) -> Self {
        Self {
            name: name.into(),
            color,
            points,
        }
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let is_dock = dock::fits(frame.area());
    app.set_dock(is_dock);
    if is_dock {
        dock::draw(frame, app);
        return;
    }
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    draw_header(frame, app, header);
    if let Some(logs) = &app.logs {
        draw_logs(frame, logs, body);
    } else {
        app.areas = if app.expanded {
            vec![(app.focus, body)]
        } else {
            layout(body, app)
        };
        if !app.areas.iter().any(|(panel, _)| *panel == app.focus) {
            app.focus = app
                .areas
                .last()
                .map_or(Panel::Processes, |(panel, _)| *panel);
        }
        for (panel, area) in app.areas.clone() {
            match panel {
                Panel::Cpu => draw_cpu(frame, app, area),
                Panel::Memory => draw_memory(frame, app, area),
                Panel::Network => draw_network(frame, app, area),
                Panel::Disk => draw_disk(frame, app, area),
                Panel::Usage => draw_usage(frame, app, area),
                Panel::Temperature => draw_temperatures(frame, app, area),
                Panel::Containers => draw_containers(frame, app, area),
                Panel::Processes => draw_processes(frame, app, area),
            }
        }
    }
    draw_footer(frame, app, footer);
    match &app.modal {
        Some(Modal::Help) => draw_help(frame),
        Some(Modal::Process { title, command }) => draw_process(frame, title, command),
        Some(Modal::Confirm { message, .. }) => draw_confirm(frame, message),
        None => {}
    }
}

fn layout(area: Rect, app: &App) -> Vec<(Panel, Rect)> {
    let graph_rows = match area.height {
        0..18 => 0,
        18..34 => 1,
        _ => 2,
    };
    let graph_height = (area.height / 4).clamp(7, 14);
    let [tables, graphs] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(graph_height * graph_rows),
    ])
    .areas(area);

    let mut areas = Vec::new();
    let rects =
        Layout::vertical(vec![Constraint::Length(graph_height); graph_rows as usize]).split(graphs);
    let thirds = Layout::horizontal([Constraint::Ratio(1, 3); 3]);
    if let Some(row) = rects.first() {
        let columns = thirds.areas::<3>(*row);
        areas.extend(
            [Panel::Cpu, Panel::Memory, Panel::Network]
                .into_iter()
                .zip(columns),
        );
    }
    if let Some(row) = rects.get(1) {
        let [left, middle, right] = thirds.areas(*row);
        areas.push((Panel::Disk, left));
        if app.has_temperatures() {
            areas.extend([(Panel::Usage, middle), (Panel::Temperature, right)]);
        } else {
            areas.push((Panel::Usage, middle.union(right)));
        }
    }

    let halves = [Constraint::Percentage(50); 2];
    if !app.has_docker() {
        areas.push((Panel::Processes, tables));
    } else if area.width >= SIDE_BY_SIDE_WIDTH {
        let [left, right] = Layout::horizontal(halves).areas(tables);
        areas.extend([(Panel::Containers, left), (Panel::Processes, right)]);
    } else if tables.height >= 12 {
        let [top, bottom] = Layout::vertical(halves).areas(tables);
        areas.extend([(Panel::Containers, top), (Panel::Processes, bottom)]);
    } else {
        // 両方を並べると数行しか見えないため、片方だけを大きく出し、もう片方は見出しに畳む
        let sizes = match app.focus {
            Panel::Processes => [Constraint::Length(2), Constraint::Min(0)],
            _ => [Constraint::Min(0), Constraint::Length(2)],
        };
        let [top, bottom] = Layout::vertical(sizes).areas(tables);
        areas.extend([(Panel::Containers, top), (Panel::Processes, bottom)]);
    }
    areas
}

fn panel(app: &App, kind: Panel, title: impl Into<Line<'static>>) -> Block<'static> {
    let color = if app.focus == kind { ACCENT } else { MUTED };
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(title)
}

fn graph_panel(app: &App, kind: Panel, title: impl Into<Line<'static>>) -> Block<'static> {
    let window = Line::from(format!(" {}s ", app.window)).fg(MUTED);
    panel(app, kind, title).title_bottom(window)
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec![" mktop ".fg(Color::Black).bg(ACCENT).bold()];
    if let Some(system) = &app.system {
        let [one, five, fifteen] = system.load;
        spans.push(format!(" {} ", system.hostname).bold());
        spans.push(format!(" up {} ", duration(system.uptime)).into());
        spans.push(format!(" load {one:.2} {five:.2} {fifteen:.2} ").into());
    }
    for (index, host) in app.hosts.iter().enumerate() {
        spans.push(" docker:".fg(MUTED));
        spans.push(format!("{} ", host.name).into());
        spans.push(match &host.status {
            HostStatus::Connecting => "connecting ".fg(Color::Yellow),
            HostStatus::Up => {
                let (running, total) = app.container_counts(index);
                format!("● {running}/{total} ").fg(Color::Green)
            }
            HostStatus::Down(_) => "● down ".fg(Color::Red),
        });
    }
    if app.frozen {
        spans.push(" FROZEN ".fg(Color::Black).bg(Color::Yellow));
    }
    frame.render_widget(Line::from(spans), area);
}

fn draw_footer(frame: &mut Frame, app: &mut App, area: Rect) {
    if app.filtering {
        let line = Line::from(vec![
            " filter: ".fg(ACCENT),
            app.active_filter().clone().into(),
            "█".into(),
            "  Enter apply  Esc clear".fg(MUTED),
        ]);
        frame.render_widget(line, area);
        return;
    }
    if let Some(notice) = &app.notice {
        let color = if notice.is_error {
            Color::Red
        } else {
            Color::Green
        };
        frame.render_widget(Line::from(format!(" {}", notice.text)).fg(color), area);
        return;
    }
    let hints: &[(&str, &str)] = if app.logs.is_some() {
        &[
            ("↑↓", "scroll"),
            ("←→", "pan"),
            ("G", "follow"),
            ("/", "filter"),
            ("Esc", "back"),
        ]
    } else {
        match app.focus {
            Panel::Containers => &[
                ("?", "help"),
                ("Tab", "focus"),
                ("↑↓", "switch container"),
                ("Esc", "show all"),
                ("l", "logs"),
                ("s", "start/stop"),
                ("r", "restart"),
                ("D", "remove"),
                ("a", "all"),
                ("/", "filter"),
                ("c/m/n/u", "sort"),
            ],
            Panel::Processes => &[
                ("?", "help"),
                ("Tab", "focus"),
                ("Enter", "full command"),
                ("t", "tree"),
                ("x/X", "term/kill"),
                ("/", "filter"),
                ("c/m/n/p/u", "sort"),
                ("e", "expand"),
                ("Esc", "unlink"),
            ],
            _ => &[
                ("?", "help"),
                ("Tab", "focus"),
                ("e", "expand"),
                ("+/-", "zoom"),
                ("f", "freeze"),
            ],
        }
    };
    let spans: Vec<Span> = hints
        .iter()
        .flat_map(|(key, label)| [format!(" {key} ").fg(ACCENT), format!("{label} ").fg(MUTED)])
        .collect();
    frame.render_widget(Line::from(spans), area);
}

fn points(app: &App, value: impl Fn(&Sample) -> f64) -> Points {
    let now = latest(app);
    let window = app.window as f64;
    to_points(app.samples.iter().map(|s| (s.at, value(s))), now, window)
}

/// 停止中もグラフが流れないよう、現在時刻ではなく最後の計測時刻を右端にする。
fn latest(app: &App) -> Instant {
    app.samples.back().map_or_else(Instant::now, |s| s.at)
}

fn to_points(values: impl Iterator<Item = (Instant, f64)>, now: Instant, window: f64) -> Points {
    values
        .map(|(at, value)| (-now.saturating_duration_since(at).as_secs_f64(), value))
        .filter(|(x, _)| *x >= -window)
        .collect()
}

fn linked_series<V: Into<Option<f64>>>(
    app: &App,
    value: impl Fn(&ContainerStats) -> V,
) -> Option<Series> {
    let container = app.linked_container()?;
    let values = container
        .history
        .iter()
        .filter_map(|(at, stats)| Some((*at, value(stats).into()?)));
    let points = to_points(values, latest(app), app.window as f64);
    Some(Series::new(container.summary.name.clone(), LINKED, points))
}

fn draw_chart(
    frame: &mut Frame,
    app: &App,
    block: Block,
    area: Rect,
    series: &[Series],
    max: f64,
    label: fn(f64) -> String,
) {
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let labels = [label(max), label(0.0)];
    let label_width = labels.iter().map(|l| l.chars().count()).max().unwrap_or(0) as u16 + 1;
    let [axis, plot] =
        Layout::horizontal([Constraint::Length(label_width), Constraint::Min(0)]).areas(inner);
    let [top, _, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(axis);
    for (text, rect) in labels.into_iter().zip([top, bottom]) {
        frame.render_widget(Line::from(text).fg(MUTED), rect);
    }
    // Chartは系列ごとに文字を上書きし、近い線を消してしまうため、1つのCanvasに重ねて描く
    let canvas = Canvas::default()
        .marker(Marker::Braille)
        .x_bounds([-(app.window as f64), 0.0])
        .y_bounds([0.0, max])
        .paint(|ctx| {
            for s in series {
                for pair in s.points.windows(2) {
                    let [(x1, y1), (x2, y2)] = [pair[0], pair[1]];
                    ctx.draw(&canvas::Line::new(x1, y1, x2, y2, s.color));
                }
            }
        });
    frame.render_widget(canvas, plot);
}

fn percent_label(value: f64) -> String {
    format!("{value:>3.0}%")
}

fn draw_cpu(frame: &mut Frame, app: &App, area: Rect) {
    let Some(system) = &app.system else {
        let block = panel(app, Panel::Cpu, " CPU ");
        frame.render_widget(Paragraph::new("collecting…").block(block), area);
        return;
    };
    let cores = cores_used(system.cpu, system.cores.len());
    let mut title = vec![
        " CPU ".bold(),
        format!("{:.1}% ({cores} cores) ", system.cpu).fg(ACCENT),
    ];
    let mut series: Vec<_> = (0..system.cores.len())
        .map(|core| {
            let points = points(app, |s| s.cores.get(core).copied().unwrap_or(0.0));
            Series::new(format!("cpu{core}"), core_color(core), points)
        })
        .collect();
    series.push(Series::new("avg", ACCENT, points(app, |s| s.cpu)));
    if let Some(linked) = linked_series(app, |s| s.cpu / s.online_cpus.max(1) as f64) {
        // 連動中は、コンテナの線がコア別の線に埋もれないようにする
        series.retain(|s| s.name == "avg");
        let stats = app.linked_container().and_then(|c| c.stats.as_ref());
        title.push(usage_legend(&linked, |percent| {
            stats.map(|s| cores_used(percent, s.online_cpus.max(1) as usize))
        }));
        series.push(linked);
    }
    let block = graph_panel(app, Panel::Cpu, title);
    let inner = block.inner(area);
    let per_column = inner.height.max(1) as usize;
    let columns = system.cores.len().div_ceil(per_column) as u16;
    let legend_width = columns.min(inner.width / 3 / 12) * 12;
    let [graph, cores] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(legend_width)]).areas(inner);
    frame.render_widget(block, area);
    draw_chart(
        frame,
        app,
        Block::new(),
        graph,
        &series,
        100.0,
        percent_label,
    );

    for (core, usage) in system.cores.iter().enumerate() {
        let x = cores.x + (core / per_column) as u16 * 12;
        let y = cores.y + (core % per_column) as u16;
        if x + 12 > cores.right() {
            break;
        }
        let line = Line::from(vec![
            format!(" {:<5}", format!("cpu{core}")).fg(core_color(core)),
            format!("{usage:>4.0}%").fg(load_color(*usage)),
        ]);
        frame.render_widget(line, Rect::new(x, y, 12, 1));
    }
}

fn core_color(core: usize) -> Color {
    CORE_COLORS[core % CORE_COLORS.len()]
}

fn load_color(percent: f64) -> Color {
    match percent {
        p if p >= 80.0 => Color::Red,
        p if p >= 50.0 => Color::Yellow,
        _ => Color::Reset,
    }
}

/// 全コアに対する使用率を、「使用中のコア数/全コア数」で表す。
fn cores_used(percent: f64, cores: usize) -> String {
    format!("{:.1}/{cores}", percent / 100.0 * cores as f64)
}

/// コンテナが使用中のコア数と、使えるコア数。
fn container_cores(stats: &ContainerStats) -> String {
    let limit = (stats.cpu_limit * 100.0).round() / 100.0;
    format!("{:.1}/{limit}", stats.cpu / 100.0)
}

fn container_memory(stats: &ContainerStats) -> String {
    match stats.mem_limit {
        0 => bytes(stats.mem),
        limit => bytes_used(stats.mem, limit),
    }
}

fn bytes_used(used: u64, total: u64) -> String {
    format!("{}/{}", bytes(used), bytes(total))
}

/// 使用率に、`fraction`が返す「使用量/全体」を添える。
fn usage_legend(series: &Series, fraction: impl Fn(f64) -> Option<String>) -> Span<'static> {
    let latest = series.points.last().map_or(0.0, |(_, y)| *y);
    let fraction = fraction(latest).map_or_else(String::new, |f| format!("({f}) "));
    format!("{} {latest:.1}% {fraction}", series.name).fg(series.color)
}

fn legend(series: &Series, format: fn(f64) -> String) -> Span<'static> {
    let latest = series.points.last();
    let latest = latest.map_or("-".into(), |(_, y)| format(*y));
    format!("{} {latest} ", series.name).fg(series.color)
}

fn draw_memory(frame: &mut Frame, app: &App, area: Rect) {
    let mut title = vec![" Memory ".bold()];
    if let Some(s) = &app.system {
        let percent = app.samples.back().map_or(0.0, |sample| sample.mem);
        let used = bytes_used(s.mem_used, s.mem_total);
        title.push(format!("{percent:.1}% ({used}) ").fg(Color::Green));
    }
    let mut series = vec![
        Series::new("swap", Color::Yellow, points(app, |s| s.swap)),
        Series::new("ram", Color::Green, points(app, |s| s.mem)),
    ];
    if let Some(linked) = linked_series(app, |s| s.mem as f64 / s.mem_limit.max(1) as f64 * 100.0) {
        let stats = app.linked_container().and_then(|c| c.stats.as_ref());
        title.push(usage_legend(&linked, |_| {
            let stats = stats.filter(|s| s.mem_limit > 0)?;
            Some(bytes_used(stats.mem, stats.mem_limit))
        }));
        series.push(linked);
    }
    // 幅が足りないときは、末尾のswapから切れるようにする
    if let Some(s) = app.system.as_ref().filter(|s| s.swap_total > 0) {
        let swap = format!("swap {} ", bytes_used(s.swap_used, s.swap_total));
        title.push(swap.fg(Color::Yellow));
    }
    let block = graph_panel(app, Panel::Memory, title);
    draw_chart(frame, app, block, area, &series, 100.0, percent_label);
}

fn draw_network(frame: &mut Frame, app: &App, area: Rect) {
    let mut series = vec![
        Series::new("↓", Color::Green, points(app, |s| s.net_rx)),
        Series::new("↑", Color::Yellow, points(app, |s| s.net_tx)),
    ];
    series.extend(linked_series(app, ContainerStats::net));
    draw_rates(frame, app, Panel::Network, "Network", area, &series);
}

fn draw_rates(
    frame: &mut Frame,
    app: &App,
    kind: Panel,
    name: &str,
    area: Rect,
    series: &[Series],
) {
    let mut title = vec![format!(" {name} ").bold()];
    title.extend(series.iter().map(|s| legend(s, rate)));
    let peak = series
        .iter()
        .flat_map(|s| s.points.iter().map(|(_, y)| *y))
        .fold(1024.0, f64::max);
    let block = graph_panel(app, kind, title);
    draw_chart(frame, app, block, area, series, peak * 1.1, |v| {
        format!("{:>6}", bytes(v as u64))
    });
}

fn draw_disk(frame: &mut Frame, app: &App, area: Rect) {
    let mut series = vec![
        Series::new("R", Color::Green, points(app, |s| s.disk_read)),
        Series::new("W", Color::Yellow, points(app, |s| s.disk_write)),
    ];
    series.extend(linked_series(app, |s| s.disk_read + s.disk_write));
    draw_rates(frame, app, Panel::Disk, "Disk", area, &series);
}

fn draw_usage(frame: &mut Frame, app: &App, area: Rect) {
    const USED_WIDTH: u16 = 60;
    let has_used = area.width >= USED_WIDTH;
    let rows = app.system.iter().flat_map(|s| &s.disks).map(|disk| {
        let used = disk.used as f64 / disk.total.max(1) as f64 * 100.0;
        let mut cells = vec![
            Cell::new(disk.mount.clone()),
            right(format!("{used:.0}%")).fg(load_color(used)),
            right(bytes(disk.total.saturating_sub(disk.used))),
            right(bytes(disk.total)),
            right(rate(disk.read)),
            right(rate(disk.write)),
        ];
        if has_used {
            cells.insert(2, right(bytes(disk.used)));
        }
        Row::new(cells)
    });
    let mut columns = vec![
        ("MOUNT", Constraint::Fill(1)),
        ("USE%", Constraint::Length(4)),
        ("FREE", Constraint::Length(5)),
        ("TOTAL", Constraint::Length(5)),
        ("READ", Constraint::Length(7)),
        ("WRITE", Constraint::Length(7)),
    ];
    if has_used {
        columns.insert(2, ("USED", Constraint::Length(5)));
    }
    let header = columns
        .iter()
        .map(|(label, _)| header_text(label.to_string(), *label != "MOUNT"));
    let table = Table::new(rows, columns.iter().map(|(_, width)| *width))
        .header(Row::new(header))
        .block(panel(app, Panel::Usage, " Disk usage ".bold()));
    frame.render_widget(table, area);
}

fn draw_temperatures(frame: &mut Frame, app: &App, area: Rect) {
    let rows = app
        .system
        .iter()
        .flat_map(|s| &s.temps)
        .map(|(label, celsius)| {
            Row::new([
                Cell::new(label.clone()),
                right(format!("{celsius:.0}°C")).fg(load_color(*celsius as f64)),
            ])
        });
    let block = panel(app, Panel::Temperature, " Temperature ".bold());
    let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(6)]).block(block);
    frame.render_widget(table, area);
}

fn header_cell(label: &str, sort: Sort, by: Option<SortBy>, right: bool) -> Cell<'static> {
    let text = match by {
        Some(by) if by == sort.by => {
            format!("{label}{}", if sort.descending { "▼" } else { "▲" })
        }
        _ => label.to_string(),
    };
    header_text(text, right)
}

/// 常時表示では枠線に重ねるため、セル全体ではなく文字だけに色を付ける。
fn header_text(text: String, right: bool) -> Cell<'static> {
    let line = Line::from(text.fg(ACCENT).bold());
    Cell::new(if right { line.right_aligned() } else { line })
}

fn right(text: String) -> Cell<'static> {
    Cell::new(Line::from(text).right_aligned())
}

struct Column<T: ?Sized> {
    label: &'static str,
    width: Constraint,
    sort: Option<SortBy>,
    right: bool,
    /// パネルの幅がこの値以上のときだけ表示する。
    min_width: u16,
    /// 最後の引数は列の幅。
    cell: fn(&App, &T, u16) -> Cell<'static>,
}

fn draw_table<T>(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    block: Block,
    columns: &[Column<T>],
    rows: &[&T],
    (sort, selected): (Sort, usize),
) -> usize {
    let inner = block.inner(area);
    let height = inner.height;
    let shown: Vec<_> = columns
        .iter()
        .filter(|c| area.width >= c.min_width)
        .collect();
    let widths = Layout::horizontal(shown.iter().map(|c| c.width))
        .spacing(1)
        .split(inner);
    let header = Row::new(
        shown
            .iter()
            .map(|c| header_cell(c.label, sort, c.sort, c.right)),
    );
    let body = rows.iter().map(|row| {
        let cells = shown.iter().zip(widths.iter());
        Row::new(cells.map(|(c, rect)| (c.cell)(app, row, rect.width)))
    });
    let table = Table::new(body, shown.iter().map(|c| c.width))
        .header(header)
        .row_highlight_style(Style::new().bg(SELECTED))
        .block(block);
    let mut state = centered_state(rows.len(), selected, height);
    frame.render_stateful_widget(table, area, &mut state);
    state.offset()
}

/// `height`は見出し行を含む表の高さ。
fn centered_state(rows: usize, selected: usize, height: u16) -> TableState {
    let height = height.saturating_sub(1) as usize;
    let offset = selected
        .saturating_sub(height / 2)
        .min(rows.saturating_sub(height));
    TableState::new()
        .with_offset(offset)
        .with_selected((rows > 0).then_some(selected))
}

fn stat_cell(container: &Container, text: impl Fn(&ContainerStats) -> String) -> Cell<'static> {
    right(container.stats.as_ref().map_or("-".into(), text))
}

/// 値が取れないときは、通信がない`0B/s`と区別する。
fn measured_rate(value: Option<f64>) -> String {
    value.map_or("-".into(), rate)
}

fn container_columns(has_many_hosts: bool) -> Vec<Column<Container>> {
    let mut columns = vec![
        Column {
            label: "NAME",
            width: Constraint::Fill(1),
            sort: Some(SortBy::Name),
            right: false,
            min_width: 0,
            cell: |app, c: &Container, _| {
                let color = match c.summary.state.as_str() {
                    "running" if c.summary.status.contains("unhealthy") => Color::Red,
                    "running" => Color::Green,
                    "paused" | "restarting" => Color::Yellow,
                    _ => MUTED,
                };
                let is_linked = app.linked.as_ref() == Some(&c.key);
                let name = Span::from(c.summary.name.clone());
                Cell::new(Line::from(vec![
                    "● ".fg(color),
                    if is_linked {
                        name.fg(LINKED).bold()
                    } else {
                        name
                    },
                ]))
            },
        },
        Column {
            label: "CPU%",
            width: Constraint::Length(6),
            sort: Some(SortBy::Cpu),
            right: true,
            min_width: 0,
            cell: |_, c, _| {
                let usage = c.stats.as_ref().map_or(0.0, |s| s.cpu);
                stat_cell(c, |s| format!("{:.1}", s.cpu)).fg(load_color(usage))
            },
        },
        Column {
            label: "CORES",
            width: Constraint::Length(8),
            sort: None,
            right: true,
            min_width: 0,
            cell: |_, c, _| stat_cell(c, container_cores),
        },
        Column {
            label: "MEM",
            width: Constraint::Length(7),
            sort: Some(SortBy::Memory),
            right: true,
            min_width: 0,
            cell: |_, c, _| stat_cell(c, |s| bytes(s.mem)),
        },
        Column {
            label: "NET↓",
            width: Constraint::Length(7),
            sort: None,
            right: true,
            min_width: 0,
            cell: |_, c, _| stat_cell(c, |s| measured_rate(s.net_rx)),
        },
        Column {
            label: "NET↑",
            width: Constraint::Length(7),
            sort: None,
            right: true,
            min_width: 0,
            cell: |_, c, _| stat_cell(c, |s| measured_rate(s.net_tx)),
        },
        Column {
            label: "DISK R",
            width: Constraint::Length(7),
            sort: None,
            right: true,
            min_width: 0,
            cell: |_, c, _| stat_cell(c, |s| rate(s.disk_read)),
        },
        Column {
            label: "DISK W",
            width: Constraint::Length(7),
            sort: None,
            right: true,
            min_width: 0,
            cell: |_, c, _| stat_cell(c, |s| rate(s.disk_write)),
        },
        Column {
            label: "STATUS",
            width: Constraint::Fill(1),
            sort: Some(SortBy::Uptime),
            right: false,
            min_width: 0,
            cell: |_, c, _| Cell::new(c.summary.status.clone()),
        },
        Column {
            label: "IMAGE",
            width: Constraint::Fill(1),
            sort: None,
            right: false,
            min_width: 0,
            cell: |_, c, _| Cell::new(c.summary.image.clone()).fg(MUTED),
        },
    ];
    if has_many_hosts {
        columns.push(Column {
            label: "HOST",
            width: Constraint::Fill(1),
            sort: None,
            right: false,
            min_width: 0,
            cell: |app, c, _| Cell::new(app.hosts[c.key.host].name.clone()).fg(ACCENT),
        });
    }
    columns
}

/// 名前の長さと表の幅に合わせて列を選ぶ。余った幅は、伸縮する列（なければ名前）に回す。
fn fit_container_columns(columns: &mut Vec<Column<Container>>, rows: &[&Container], width: u16) {
    const MEMORY_LIMIT_WIDTH: u16 = 11;
    const MIN_NAME_WIDTH: u16 = 14;
    /// 優先する順。同じ組の列は、まとめて表示するか省く。
    const OPTIONAL: [&[&str]; 7] = [
        &["CORES"],
        &["STATUS"],
        &["NET↓", "NET↑"],
        &["DISK R", "DISK W"],
        &["IMAGE"],
        &["NET"],
        &["CPU HISTORY"],
    ];
    // 列の間の1文字を含む
    let needed = |column: &Column<Container>| match (column.width, column.label) {
        (Constraint::Length(width), _) => width + 1,
        (_, "STATUS") => 15,
        (_, "IMAGE") => 17,
        _ => 9,
    };
    let names = rows.iter().map(|c| Span::from(&c.summary.name).width());
    let longest = (names.max().unwrap_or(0) as u16).saturating_add(2);
    let name = longest.min(MIN_NAME_WIDTH.max(width / 3));
    let is_optional = |label| OPTIONAL.iter().any(|group| group.contains(&label));
    let mut used = name
        + columns
            .iter()
            .filter(|c| c.label != "NAME" && !is_optional(c.label))
            .map(needed)
            .sum::<u16>();

    let mut shown: Vec<&str> = Vec::new();
    if let Some(memory) = columns.iter_mut().find(|c| c.label == "MEM") {
        let limited = used - needed(memory) + MEMORY_LIMIT_WIDTH + 1;
        if limited <= width {
            used = limited;
            memory.width = Constraint::Length(MEMORY_LIMIT_WIDTH);
            memory.cell = |_, c, _| stat_cell(c, container_memory);
            for group in OPTIONAL {
                let added = columns.iter().filter(|c| group.contains(&c.label));
                let total = used + added.map(needed).sum::<u16>();
                if total > width {
                    break;
                }
                used = total;
                shown.extend(group);
            }
        }
    }
    columns.retain(|c| !is_optional(c.label) || shown.contains(&c.label));
    let is_flexible = |c: &Column<Container>| matches!(c.width, Constraint::Fill(_));
    if columns.iter().skip(1).any(is_flexible) {
        let spare = width.saturating_sub(used);
        columns[0].width = Constraint::Length(longest.min(name + spare));
    }
}

fn draw_containers(frame: &mut Frame, app: &mut App, area: Rect) {
    let rows = app.visible_containers();
    let mut title = vec![" Containers ".bold(), format!("{} ", rows.len()).into()];
    title.extend(filter_label(&app.container_list.filter));
    let block = panel(app, Panel::Containers, title);
    let errors: Vec<_> = app
        .hosts
        .iter()
        .filter_map(|host| match &host.status {
            HostStatus::Down(error) => Some(Line::from(format!("{}: {error}", host.name))),
            _ => None,
        })
        .collect();
    if rows.is_empty() && !errors.is_empty() {
        let message = Paragraph::new(errors)
            .fg(Color::Red)
            .wrap(Wrap { trim: true });
        frame.render_widget(message.block(block), area);
        return;
    }
    let list = (
        app.container_list.sort,
        app.container_list.selection.index(),
    );
    let mut columns = container_columns(app.hosts.len() > 1);
    fit_container_columns(&mut columns, &rows, block.inner(area).width);
    let offset = draw_table(frame, app, area, block, &columns, &rows, list);
    app.first_rows.insert(Panel::Containers, offset);
}

fn filter_label(filter: &str) -> Option<Span<'static>> {
    (!filter.is_empty()).then(|| format!("/{filter} ").fg(Color::Yellow))
}

fn command_cell(app: &App, prefix: &str, summary: String) -> Cell<'static> {
    let mut spans = vec![prefix.to_string().fg(MUTED)];
    if app.has_icons {
        let (icon, color) = icon::of(&summary);
        spans.push(format!("{icon} ").fg(color));
    }
    spans.push(summary.into());
    Cell::new(Line::from(spans))
}

fn state_cell(state: &str) -> Cell<'static> {
    let color = match state {
        "run" => Color::Green,
        "disk" | "stop" => Color::Yellow,
        "zombie" | "dead" => Color::Red,
        _ => MUTED,
    };
    Cell::new(state.to_string()).fg(color)
}

fn process_columns<'a>() -> Vec<Column<ProcessRow<'a>>> {
    vec![
        Column {
            label: "PID",
            width: Constraint::Length(PID_WIDTH),
            sort: Some(SortBy::Pid),
            right: true,
            min_width: 0,
            cell: |_, p, _| right(p.pid.to_string()),
        },
        Column {
            label: "COMMAND",
            width: Constraint::Fill(3),
            sort: Some(SortBy::Name),
            right: false,
            min_width: 0,
            cell: |app, p, _| command_cell(app, &p.prefix, p.summary.clone()),
        },
        Column {
            label: "CPU%",
            width: Constraint::Length(7),
            sort: Some(SortBy::Cpu),
            right: true,
            min_width: 0,
            cell: |_, p, _| right(format!("{:.1}", p.cpu)).fg(load_color(p.cpu)),
        },
        Column {
            label: "MEM",
            width: Constraint::Length(7),
            sort: Some(SortBy::Memory),
            right: true,
            min_width: 0,
            cell: |_, p, _| right(bytes(p.mem)),
        },
        Column {
            label: "MEM%",
            width: Constraint::Length(5),
            sort: None,
            right: true,
            min_width: 85,
            cell: |app, p, _| {
                let total = app.system.as_ref().map_or(0, |s| s.mem_total).max(1);
                right(format!("{:.1}", p.mem as f64 / total as f64 * 100.0))
            },
        },
        Column {
            label: "STATE",
            width: Constraint::Length(6),
            sort: None,
            right: false,
            min_width: 70,
            cell: |_, p, _| state_cell(p.state),
        },
        Column {
            label: "UPTIME",
            width: Constraint::Length(8),
            sort: Some(SortBy::Uptime),
            right: true,
            min_width: 70,
            cell: |_, p, _| right(duration(p.uptime)),
        },
        Column {
            label: "READ",
            width: Constraint::Length(8),
            sort: None,
            right: true,
            min_width: 120,
            cell: |_, p, _| right(rate(p.read)),
        },
        Column {
            label: "WRITE",
            width: Constraint::Length(8),
            sort: None,
            right: true,
            min_width: 120,
            cell: |_, p, _| right(rate(p.write)),
        },
        Column {
            label: "USER",
            width: Constraint::Length(9),
            sort: None,
            right: false,
            min_width: 100,
            cell: |_, p, _| Cell::new(p.user.clone()),
        },
        Column {
            label: "CONTAINER",
            width: Constraint::Fill(2),
            sort: None,
            right: false,
            min_width: 60,
            cell: |app, p, _| {
                let name = p.container_id.as_deref().map(|id| {
                    app.container_name(id)
                        .map_or_else(|| id.chars().take(12).collect(), str::to_string)
                });
                Cell::new(name.unwrap_or_default()).fg(LINKED)
            },
        },
    ]
}

fn draw_processes(frame: &mut Frame, app: &mut App, area: Rect) {
    let mut title = vec![" Processes ".bold()];
    if let Some(container) = app.linked_container() {
        title.push(format!("in {} ", container.summary.name).fg(LINKED));
    }
    if app.is_tree {
        title.push("tree ".fg(MUTED));
    }
    title.extend(filter_label(&app.process_list.filter));
    let selected = app.process_list.selection.index();

    let offset = match app.top_fallback() {
        Some(Ok(top)) => {
            title.push("via docker top ".fg(MUTED));
            let block = panel(app, Panel::Processes, title);
            draw_top(frame, app, top, block, area, selected)
        }
        Some(Err(error)) => {
            let block = panel(app, Panel::Processes, title);
            let message = Paragraph::new(format!("docker top: {error}")).fg(Color::Red);
            frame.render_widget(message.wrap(Wrap { trim: true }).block(block), area);
            0
        }
        None => {
            let rows = app.visible_processes();
            let is_waiting = rows.is_empty()
                && app.process_list.filter.is_empty()
                && app.linked_container().is_some_and(Container::is_running);
            if is_waiting {
                let block = panel(app, Panel::Processes, title);
                frame.render_widget(Paragraph::new("loading…").fg(MUTED).block(block), area);
                return;
            }
            title.insert(1, format!("{} ", rows.len()).into());
            let block = panel(app, Panel::Processes, title);
            let list = (app.process_list.sort, selected);
            let mut columns = process_columns();
            // 絞り込み中はどの行も同じコンテナなので、コマンドに幅を譲る
            columns.retain(|c| c.label != "CONTAINER" || app.linked.is_none());
            let rows: Vec<_> = rows.iter().collect();
            draw_table(frame, app, area, block, &columns, &rows, list)
        }
    };
    app.first_rows.insert(Panel::Processes, offset);
}

fn draw_top(
    frame: &mut Frame,
    app: &App,
    top: &TopTable,
    block: Block,
    area: Rect,
    selected: usize,
) -> usize {
    let height = block.inner(area).height;
    let rows = app.filtered_top(top);
    let command = top.titles.len().saturating_sub(1);
    let is_shown = |title: &str| match title {
        "PPID" => false,
        "%CPU" | "MEM" | "TIME" => true,
        "%MEM" => !app.is_dock && area.width >= 85,
        "STATE" | "UPTIME" => !app.is_dock && area.width >= 70,
        _ => !app.is_dock,
    };
    let pid = top.titles.iter().position(|title| title == "PID");
    let others = (0..command).filter(|i| Some(*i) != pid && is_shown(&top.titles[*i]));
    let columns: Vec<_> = pid.into_iter().chain([command]).chain(others).collect();
    let widths = columns.iter().map(|column| {
        if *column == command {
            return Constraint::Fill(1);
        }
        let cells = rows
            .iter()
            .filter_map(|(_, row)| row.get(*column))
            .chain(top.titles.get(*column));
        let width = cells.map(|cell| cell.chars().count()).max().unwrap_or(0) as u16;
        Constraint::Length(if Some(*column) == pid {
            PID_WIDTH
        } else {
            width
        })
    });
    let text = |row: &[String], column: usize| row.get(column).cloned().unwrap_or_default();
    let body = rows.iter().map(|(prefix, row)| {
        Row::new(columns.iter().map(|column| {
            if *column == command {
                command_cell(app, prefix, command::summarize_line(&text(row, command)))
            } else if top.titles[*column] == "STATE" {
                state_cell(&text(row, *column))
            } else {
                right(text(row, *column))
            }
        }))
    });
    let header = Row::new(columns.iter().map(|column| {
        let title = text(&top.titles, *column);
        let is_right = *column != command && title != "STATE";
        header_text(title, is_right)
    }));
    let table = Table::new(body, widths)
        .header(header)
        .row_highlight_style(Style::new().bg(SELECTED))
        .block(block);
    let mut state = centered_state(rows.len(), selected, height);
    frame.render_stateful_widget(table, area, &mut state);
    state.offset()
}

fn logs_title(logs: &LogView) -> Line<'static> {
    let mut title = vec![" Logs ".bold(), format!("{} ", logs.name).fg(LINKED)];
    title.extend(filter_label(&logs.filter));
    title.push(match (&logs.ended, logs.scroll) {
        (Some(reason), _) => format!("({reason}) ").fg(Color::Yellow),
        (None, 0) => "following ".fg(Color::Green),
        (None, lines) => format!("-{lines} lines ").fg(MUTED),
    });
    Line::from(title)
}

fn draw_logs(frame: &mut Frame, logs: &LogView, area: Rect) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(logs_title(logs));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    draw_log_lines(frame, logs, inner);
}

fn draw_log_lines(frame: &mut Frame, logs: &LogView, area: Rect) {
    let visible = logs.visible();
    let height = area.height as usize;
    let end = (visible.len() - logs.scroll.min(visible.len())).max(height.min(visible.len()));
    let lines: Vec<Line> = visible[end.saturating_sub(height)..end]
        .iter()
        .map(|line| log_line(&line.text, line.is_stderr))
        .collect();
    frame.render_widget(Paragraph::new(lines).scroll((0, logs.column)), area);
}

fn log_line(text: &str, is_stderr: bool) -> Line<'static> {
    let spans = match text.into_text() {
        Ok(parsed) => parsed
            .lines
            .into_iter()
            .flat_map(|line| line.spans)
            .collect(),
        Err(_) => vec![Span::from(text.to_string())],
    };
    let line = Line::from(spans);
    if is_stderr {
        line.fg(Color::LightRed)
    } else {
        line
    }
}

fn popup(frame: &mut Frame, width: u16, height: u16) -> Rect {
    let area = frame.area();
    let area = area.centered(
        Constraint::Length(width.min(area.width)),
        Constraint::Length(height.min(area.height)),
    );
    frame.render_widget(Clear, area);
    area
}

fn draw_confirm(frame: &mut Frame, message: &str) {
    let width = (message.chars().count() as u16 + 6).clamp(36, 80);
    let area = popup(frame, width, 6);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(Color::Red))
        .title(" Confirm ");
    let text = vec![
        Line::from(message.to_string()),
        Line::default(),
        Line::from(vec![
            "y".fg(Color::Red).bold(),
            " yes   ".into(),
            "n".bold(),
            " no".into(),
        ]),
    ];
    let body = Paragraph::new(text).centered().wrap(Wrap { trim: true });
    frame.render_widget(body.block(block), area);
}

fn draw_process(frame: &mut Frame, title: &str, command: &str) {
    let width = (frame.area().width * 4 / 5).max(40);
    let lines = Line::from(command).width() as u16 / width.saturating_sub(2) + 2;
    let area = popup(frame, width, lines + 2);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(format!(" {title} "));
    let body = Paragraph::new(command.to_string()).wrap(Wrap { trim: false });
    frame.render_widget(body.block(block), area);
}

fn draw_help(frame: &mut Frame) {
    let area = popup(frame, 72, HELP.len() as u16 + 2);
    let lines: Vec<Line> = HELP
        .iter()
        .map(|(key, text)| match *key {
            "" => Line::from(format!(" {text}")).fg(ACCENT).bold(),
            key => Line::from(vec![format!("   {key:<24}").bold(), (*text).into()]),
        })
        .collect();
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(" Help ");
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::app::tests::{app, press};

    fn render(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn every_screen_renders_at_any_size() {
        for (width, height) in [
            (1, 1),
            (20, 5),
            (60, 1),
            (60, 2),
            (80, 4),
            (160, 6),
            (160, 19),
            (80, 24),
            (100, 30),
            (200, 60),
        ] {
            let mut app = app();
            render(&mut app, width, height);
            for code in [
                KeyCode::Enter,
                KeyCode::Char('?'),
                KeyCode::Esc,
                KeyCode::Char('D'),
            ] {
                press(&mut app, code);
                render(&mut app, width, height);
            }
            press(&mut app, KeyCode::Char('n'));
            press(&mut app, KeyCode::Char('e'));
            for _ in 0..8 {
                press(&mut app, KeyCode::Tab);
                render(&mut app, width, height);
            }
            app.focus = Panel::Containers;
            press(&mut app, KeyCode::Char('l'));
            render(&mut app, width, height);
        }
    }

    #[test]
    fn overlapping_series_do_not_erase_each_other() {
        let app = app();
        let line = |y| Series::new("", Color::Red, vec![(-60.0, y), (0.0, y)]);
        let plot = |series: &[Series]| {
            let mut terminal = Terminal::new(TestBackend::new(20, 1)).unwrap();
            terminal
                .draw(|f| {
                    let area = f.area();
                    draw_chart(f, &app, Block::new(), area, series, 100.0, |_| {
                        String::new()
                    })
                })
                .unwrap();
            terminal.backend().to_string()
        };
        let both = plot(&[line(90.0), line(10.0)]);
        assert_ne!(both, plot(&[line(90.0)]));
        assert_ne!(both, plot(&[line(10.0)]));
    }

    #[test]
    fn graphs_are_laid_out_in_three_columns_below_the_lists() {
        let mut app = app();
        for has_temperatures in [false, true] {
            if has_temperatures {
                app.system.as_mut().unwrap().temps = vec![("cpu".into(), 50.0)];
            }
            render(&mut app, 150, 50);
            let top = |p| app.areas.iter().find(|(shown, _)| *shown == p).unwrap().1.y;
            assert!(top(Panel::Processes) < top(Panel::Cpu));
            assert!(top(Panel::Cpu) < top(Panel::Disk));
            let row = |panels: &[Panel]| -> Vec<_> {
                let find = |p| app.areas.iter().find(|(shown, _)| shown == p).unwrap().1;
                panels.iter().map(|p| (find(p).x, find(p).width)).collect()
            };
            assert_eq!(
                row(&[Panel::Cpu, Panel::Memory, Panel::Network]),
                [(0, 50), (50, 50), (100, 50)]
            );
            if has_temperatures {
                assert_eq!(
                    row(&[Panel::Disk, Panel::Usage, Panel::Temperature]),
                    [(0, 50), (50, 50), (100, 50)]
                );
            } else {
                assert_eq!(row(&[Panel::Disk, Panel::Usage]), [(0, 50), (50, 100)]);
            }
        }
    }

    #[test]
    fn cpu_and_memory_show_what_the_percentage_is_of() {
        let mut app = app();
        press(&mut app, KeyCode::Esc);
        let system = app.system.as_ref().unwrap();
        let cpu = format!("({} cores)", cores_used(system.cpu, system.cores.len()));
        let mem = format!("({})", bytes_used(system.mem_used, system.mem_total));
        let screen = render(&mut app, 200, 50);
        assert!(screen.contains(&cpu), "{cpu}: {screen}");
        assert!(screen.contains(&mem), "{mem}: {screen}");
        assert_eq!(cores_used(25.0, 8), "2.0/8");
    }

    #[test]
    fn processes_show_their_container() {
        let mut app = app();
        assert!(!render(&mut app, 200, 50).contains("CONTAINER"));
        press(&mut app, KeyCode::Esc);
        let screen = render(&mut app, 200, 50);
        let row = screen.lines().find(|line| line.contains("nginx")).unwrap();
        assert!(row.split("nginx").nth(1).unwrap().contains("web"));
    }
}
