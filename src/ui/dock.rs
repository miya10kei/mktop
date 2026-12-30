//! ターミナル下部の低いペインで、常に表示しておくための画面。

use std::{collections::VecDeque, time::Instant};

use super::*;

const MAX_HEIGHT: u16 = 19;
const MIN_WIDTH: u16 = 50;
const STRIP_HEIGHT: u16 = 2;
const THREE_COLUMNS_WIDTH: u16 = 110;
const STRIP_GRAPH_WIDTH: usize = 14;
/// 「12.3/16 cores」が収まる幅。
const FRACTION_WIDTH: u16 = 13;
/// グラフがこの幅より狭くなるときは、「使用量/全体」を表示しない。
const MIN_GRAPH_WIDTH: u16 = 4;

pub fn fits(area: Rect) -> bool {
    area.height <= MAX_HEIGHT && area.width >= MIN_WIDTH
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    if matches!(app.modal, Some(Modal::Help)) {
        draw_help(frame, area);
        return;
    }
    if let Some(Modal::Process { title, command }) = &app.modal {
        let area = framed(frame, area, format!(" {title} "));
        let body = Paragraph::new(command.clone()).wrap(Wrap { trim: false });
        frame.render_widget(body, area);
        return;
    }
    if let Some(logs) = &app.logs {
        let area = framed(frame, area, logs_title(logs));
        draw_log_lines(frame, logs, area);
    } else if area.height <= STRIP_HEIGHT {
        app.areas = Vec::new();
        draw_strip(frame, app, area);
    } else {
        draw_columns(frame, app, area);
    }
    draw_prompt(frame, app, area);
}

/// 画面全体を枠で囲み、内側の領域を返す。枠が入らない高さでは囲まない。
fn framed(frame: &mut Frame, area: Rect, title: impl Into<Line<'static>>) -> Rect {
    if area.height <= STRIP_HEIGHT {
        return area;
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

fn draw_columns(frame: &mut Frame, app: &mut App, area: Rect) {
    if !app.has_docker() {
        app.focus = Panel::Processes;
    } else if !matches!(app.focus, Panel::Containers | Panel::Processes) {
        app.focus = Panel::Containers;
    }
    if app.expanded {
        app.areas = vec![(app.focus, area)];
    } else {
        app.areas = if area.width >= THREE_COLUMNS_WIDTH && app.has_docker() {
            let [containers, processes, host] =
                Layout::horizontal([Constraint::Ratio(1, 3); 3]).areas(area);
            draw_host(frame, app, host);
            vec![
                (Panel::Containers, containers),
                (Panel::Processes, processes),
            ]
        } else {
            let [list, host] = Layout::horizontal([Constraint::Ratio(1, 2); 2]).areas(area);
            draw_host(frame, app, host);
            vec![(app.focus, list)]
        };
    }
    for (panel, area) in app.areas.clone() {
        frame.render_widget(super::panel(app, panel, ""), area);
        // 枠で減る行数を抑えるため、表の見出しは上の枠線に重ねる
        let table = Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            height: area.height.saturating_sub(1),
            ..area
        };
        let offset = match panel {
            Panel::Containers => draw_containers(frame, app, table),
            _ => draw_processes(frame, app, table),
        };
        app.first_rows.insert(panel, offset);
    }
}

/// 表の代わりに、枠の内側へ説明を表示する。
fn draw_message<'a>(frame: &mut Frame, table: Rect, message: impl Into<ratatui::text::Text<'a>>) {
    let area = Rect {
        y: table.y + 1,
        height: table.height.saturating_sub(1),
        ..table
    };
    frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), area);
}

fn draw_containers(frame: &mut Frame, app: &App, area: Rect) -> usize {
    let rows = app.visible_containers();
    if rows.is_empty() {
        let errors = app.hosts.iter().find_map(|host| match &host.status {
            HostStatus::Down(error) => Some(format!("{}: {error}", host.name).fg(Color::Red)),
            _ => None,
        });
        let text = errors.unwrap_or_else(|| "no running containers".fg(MUTED));
        draw_message(frame, area, text);
        return 0;
    }
    let list = (
        app.container_list.sort,
        app.container_list.selection.index(),
    );
    let mut columns = container_columns(app.hosts.len() > 1);
    fit_container_columns(&mut columns, &rows, area.width);
    draw_table(frame, app, area, Block::new(), &columns, &rows, list)
}

fn container_columns(has_many_hosts: bool) -> Vec<Column<Container>> {
    let mut columns = super::container_columns(has_many_hosts);
    columns.retain(|c| matches!(c.label, "NAME" | "CPU%" | "CORES" | "MEM" | "HOST"));
    columns.insert(
        4,
        Column {
            label: "NET",
            width: Constraint::Length(7),
            sort: None,
            right: true,
            min_width: 0,
            cell: |_, c, _| stat_cell(c, |s| measured_rate(s.net())),
        },
    );
    columns.insert(
        5,
        Column {
            label: "CPU HISTORY",
            width: Constraint::Fill(1),
            sort: None,
            right: false,
            min_width: 0,
            cell: |app, c, width| {
                let is_linked = app.linked.as_ref() == Some(&c.key);
                let color = if is_linked { LINKED } else { MUTED };
                Cell::new(container_graph(app, &c.history, width as usize)).fg(color)
            },
        },
    );
    columns
}

/// 1コア分を下限の目盛りにして、負荷の低いコンテナの細かな揺れを大きく見せない。
fn container_graph(
    app: &App,
    history: &VecDeque<(Instant, ContainerStats)>,
    width: usize,
) -> String {
    let values = history.iter().map(|(at, stats)| (*at, stats.cpu));
    let points = to_points(values, latest(app), app.window as f64);
    line_graph(&points, app, (width, 1), 100.0).concat()
}

/// 点字で描いた折れ線を、上の行から順に返す。目盛りの上限は、期間内の最大値と`floor`の大きいほうにする。
fn line_graph(
    points: &Points,
    app: &App,
    (width, height): (usize, usize),
    floor: f64,
) -> Vec<String> {
    const DOTS: [[u32; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
    let peak = points.iter().map(|(_, y)| *y).fold(floor, f64::max);
    let bottom = height * 4 - 1;
    let mut cells = vec![vec![0u32; width]; height];
    let mut previous = None;
    for (x, value) in resample(points, app.window as f64, width * 2)
        .into_iter()
        .enumerate()
    {
        let Some(value) = value else { continue };
        let y = bottom - (value / peak * bottom as f64).round() as usize;
        let from = previous.unwrap_or(y);
        for dot in from.min(y)..=from.max(y) {
            // 縦の線が太くならないよう、直前の点と同じ高さには重ねない
            if dot != from || from == y {
                cells[dot / 4][x / 2] |= DOTS[x % 2][dot % 4];
            }
        }
        previous = Some(y);
    }
    cells
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|dots| match dots {
                    0 => ' ',
                    dots => char::from_u32(0x2800 + dots).unwrap_or(' '),
                })
                .collect()
        })
        .collect()
}

/// 期間を`count`個に区切った値。計測の間隔が区切りより長いところは、前後の値から補間する。
fn resample(points: &Points, window: f64, count: usize) -> Vec<Option<f64>> {
    let mut values = vec![None::<f64>; count];
    for (x, y) in points {
        let position = ((x + window) / window * count as f64) as usize;
        let value = &mut values[position.min(count - 1)];
        *value = Some(value.map_or(*y, |max| max.max(*y)));
    }
    let known: Vec<_> = (0..count)
        .filter_map(|index| Some((index, values[index]?)))
        .collect();
    for pair in known.windows(2) {
        let [(start, from), (end, to)] = [pair[0], pair[1]];
        for (index, value) in values.iter_mut().enumerate().take(end).skip(start) {
            let progress = (index - start) as f64 / (end - start) as f64;
            *value = Some(from + (to - from) * progress);
        }
    }
    if let Some((last, value)) = known.last() {
        values[*last..].fill(Some(*value));
    }
    values
}

fn draw_processes(frame: &mut Frame, app: &App, area: Rect) -> usize {
    let selected = app.process_list.selection.index();
    let name = app.linked_container().map(|c| c.summary.name.clone());
    match app.top_fallback() {
        Some(Ok(top)) => {
            let offset = draw_top(frame, app, top, Block::new(), area, selected);
            if let Some(name) = name {
                draw_owner(frame, app, area, &name);
            }
            offset
        }
        Some(Err(error)) => {
            draw_message(frame, area, format!("docker top: {error}").fg(Color::Red));
            0
        }
        None => {
            let rows = app.visible_processes();
            let is_loading = rows.is_empty() && app.process_list.filter.is_empty();
            if let Some(name) = name.as_ref().filter(|_| is_loading) {
                let line = Line::from(vec![name.clone().fg(LINKED), " loading…".fg(MUTED)]);
                draw_message(frame, area, line);
                return 0;
            }
            let mut columns = process_columns();
            columns.retain(|c| matches!(c.label, "PID" | "COMMAND" | "CPU%" | "MEM"));
            let list = (app.process_list.sort, selected);
            let rows: Vec<_> = rows.iter().collect();
            let offset = draw_table(frame, app, area, Block::new(), &columns, &rows, list);
            if let Some(name) = name {
                draw_owner(frame, app, area, &name);
            }
            offset
        }
    }
}

/// どのコンテナのプロセスかを、COMMANDの見出しの位置に示す。
fn draw_owner(frame: &mut Frame, app: &App, area: Rect, name: &str) {
    const NUMBERS_WIDTH: u16 = 16;
    let x = area.x + PID_WIDTH + 1;
    let width = area.right().saturating_sub(x + NUMBERS_WIDTH);
    let label = Rect::new(x, area.y, width, area.height.min(1));
    let kind = if app.is_tree { " tree " } else { " processes " };
    let line = Line::from(vec![name.to_string().fg(LINKED).bold(), kind.fg(MUTED)]);
    frame.render_widget(line, label);
}

struct Metric {
    label: &'static str,
    value: String,
    /// 使用率の内訳（使用量/全体）
    fraction: Option<String>,
    color: Color,
    graph: Option<(Points, f64)>,
}

fn metrics(app: &App) -> Vec<Metric> {
    let Some(system) = &app.system else {
        return Vec::new();
    };
    let last = |points: &Points| points.last().map_or(0.0, |(_, y)| *y);
    let usage = |label, points: Points| Metric {
        label,
        value: format!("{:.0}%", last(&points)),
        fraction: None,
        color: usage_color(last(&points)),
        graph: Some((points, 100.0)),
    };
    let flow = |label, points: Points| Metric {
        label,
        value: rate(last(&points)),
        fraction: None,
        color: Color::Green,
        graph: Some((points, 1024.0 * 1024.0)),
    };
    let mut metrics = vec![
        Metric {
            fraction: Some(with_unit(cores_used(system.cpu, system.cores.len()))),
            ..usage("CPU", points(app, |s| s.cpu))
        },
        Metric {
            fraction: Some(bytes_used(system.mem_used, system.mem_total)),
            ..usage("MEM", points(app, |s| s.mem))
        },
        flow("NET", points(app, |s| s.net_rx + s.net_tx)),
        flow("DISK", points(app, |s| s.disk_read + s.disk_write)),
        Metric {
            label: "LOAD",
            value: format!("{:.1}/{}", system.load[0], system.cores.len()),
            fraction: None,
            color: usage_color(system.load[0] / system.cores.len().max(1) as f64 * 100.0),
            graph: None,
        },
    ];
    if system.swap_total > 0 {
        metrics.push(usage("SWAP", points(app, |s| s.swap)));
    }
    if let Some(disk) = system.disks.iter().find(|disk| disk.mount == "/") {
        let used = disk.used as f64 / disk.total.max(1) as f64 * 100.0;
        metrics.push(Metric {
            label: "/",
            value: format!("{used:.0}%"),
            fraction: None,
            color: usage_color(used),
            graph: None,
        });
    }
    if let Some((_, celsius)) = system.temps.first() {
        metrics.push(Metric {
            label: "TEMP",
            value: format!("{celsius:.0}°C"),
            fraction: None,
            color: usage_color(*celsius as f64),
            graph: None,
        });
    }
    metrics
}

/// 単位を付けると列に収まらないときは、値だけを返す。
fn with_unit(cores: String) -> String {
    let text = format!("{cores} cores");
    if text.len() <= FRACTION_WIDTH as usize {
        text
    } else {
        cores
    }
}

fn usage_color(percent: f64) -> Color {
    match load_color(percent) {
        Color::Reset => Color::Green,
        color => color,
    }
}

fn alert_line(app: &App) -> Option<Line<'static>> {
    let alerts = app.alerts();
    let first = alerts.first()?;
    let mut text = format!("! {first}");
    if alerts.len() > 1 {
        text = format!("! {} more, {first}", alerts.len() - 1);
    }
    Some(Line::from(text).fg(Color::Red).bold())
}

fn draw_host(frame: &mut Frame, app: &App, area: Rect) {
    let rows = area.height.saturating_sub(2) as usize;
    let mut graph_width = area.width.saturating_sub(17);
    let has_fractions = graph_width >= FRACTION_WIDTH + 2 + MIN_GRAPH_WIDTH;
    if has_fractions {
        graph_width -= FRACTION_WIDTH + 2;
    }
    let graph_width = graph_width as usize;
    let mut metrics = metrics(app);
    let graphs = metrics.iter().filter(|m| m.graph.is_some()).count().max(1);
    let graph_height = (rows / graphs).max(1);
    let mut lines: Vec<Line> = Vec::new();
    metrics.retain(|metric| {
        let height = if metric.graph.is_some() {
            graph_height
        } else {
            1
        };
        if lines.len() + height > rows {
            return true;
        }
        let graph = match &metric.graph {
            Some((points, floor)) => line_graph(points, app, (graph_width, height), *floor),
            None => vec![String::new()],
        };
        for (index, graph) in graph.into_iter().enumerate() {
            let (label, value, fraction) = match index {
                0 => (
                    metric.label,
                    metric.value.as_str(),
                    metric.fraction.as_deref().unwrap_or_default(),
                ),
                _ => ("", "", ""),
            };
            let mut line = vec![
                format!("{label:<5}").fg(MUTED),
                format!("{value:>8}  ").fg(metric.color),
            ];
            if has_fractions {
                let width = FRACTION_WIDTH as usize;
                line.push(format!("{fraction:>width$}  ").into());
            }
            line.push(graph.fg(metric.color));
            lines.push(Line::from(line));
        }
        false
    });
    // 行に入りきらない項目は、下の枠線に値だけを出す
    let bottom = alert_line(app).unwrap_or_else(|| {
        let values = metrics.iter().flat_map(|metric| {
            [
                format!(" {} ", metric.label).fg(MUTED),
                format!("{} ", metric.value).fg(metric.color),
            ]
        });
        Line::from_iter(values)
    });
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(MUTED))
        .title(" Host ".bold())
        .title_bottom(bottom);
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_strip(frame: &mut Frame, app: &App, area: Rect) {
    let mut host = Vec::new();
    for metric in metrics(app) {
        host.push(format!("{} ", metric.label).fg(MUTED));
        host.push(format!("{} ", metric.value).fg(metric.color));
        if let Some(fraction) = metric.fraction.filter(|_| area.height > 1) {
            host.push(format!("{fraction} ").into());
        }
        if let Some((points, floor)) = metric.graph.filter(|_| area.height > 1) {
            let graph = line_graph(&points, app, (STRIP_GRAPH_WIDTH, 1), floor);
            host.push(graph.concat().fg(metric.color));
        }
        host.push("  ".into());
    }
    let mut containers = Vec::new();
    if let Some(alert) = alert_line(app) {
        containers.push(
            Span::from(format!("{}   ", alert.spans[0].content))
                .fg(Color::Red)
                .bold(),
        );
    }
    for container in app.visible_containers() {
        let Some(stats) = &container.stats else {
            continue;
        };
        let name = Span::from(format!("{} ", container.summary.name));
        let is_linked = app.linked.as_ref() == Some(&container.key);
        containers.push(if is_linked { name.fg(LINKED) } else { name });
        containers.push(format!("{:.1}% ", stats.cpu).fg(load_color(stats.cpu)));
        let usage = if area.height > 1 {
            let (cores, mem) = (container_cores(stats), container_memory(stats));
            format!("{cores} cores {mem}   ")
        } else {
            format!("{}   ", bytes(stats.mem))
        };
        containers.push(usage.fg(MUTED));
    }
    let lines = if area.height > 1 {
        vec![Line::from(host), Line::from(containers)]
    } else {
        host.extend(containers);
        vec![Line::from(host)]
    };
    frame.render_widget(Paragraph::new(lines), area);
}

/// 入力や確認が必要な間だけ、最下行に重ねて表示する。
fn draw_prompt(frame: &mut Frame, app: &mut App, area: Rect) {
    let line = if let Some(Modal::Confirm { message, .. }) = &app.modal {
        Line::from(vec![
            format!(" {message} ").fg(Color::Red).bold(),
            " y".bold(),
            " yes ".into(),
            " n".bold(),
            " no ".into(),
        ])
    } else if app.filtering || app.notice.is_some() {
        Line::default()
    } else {
        return;
    };
    let bottom = Rect {
        y: area.bottom().saturating_sub(1),
        height: area.height.min(1),
        ..area
    };
    frame.render_widget(Clear, bottom);
    if app.modal.is_some() {
        frame.render_widget(line, bottom);
    } else {
        draw_footer(frame, app, bottom);
    }
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let spans: Vec<Span> = HELP
        .iter()
        .filter(|(key, _)| !key.is_empty())
        .flat_map(|(key, text)| {
            [
                format!("{key} ").fg(ACCENT).bold(),
                format!("{text}   ").into(),
            ]
        })
        .collect();
    let area = framed(frame, area, " Help ");
    let help = Paragraph::new(Line::from(spans)).wrap(Wrap { trim: true });
    frame.render_widget(help, area);
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::app::tests::app;

    fn render(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| super::super::draw(frame, app))
            .unwrap();
        let screen = terminal.backend().to_string();
        screen.lines().map(str::to_string).collect()
    }

    #[test]
    fn columns_are_ordered_containers_processes_host() {
        let mut app = app();
        let screen = render(&mut app, 160, 6);
        let row = &screen[1];
        let find = |text: &str| row.find(text).unwrap_or_else(|| panic!("{text}: {row}"));
        assert!(find("web") < find("nginx"));
        assert!(find("nginx") < find("CPU"));
        assert!(screen[0].contains("╭NAME") && screen[5].contains("╰"));
    }

    #[test]
    fn columns_have_the_same_width() {
        let mut app = app();
        for (width, expected) in [(150, vec![50, 50]), (90, vec![45])] {
            render(&mut app, width, 8);
            let widths: Vec<_> = app.areas.iter().map(|(_, area)| area.width).collect();
            assert_eq!(widths, expected);
        }
    }

    #[test]
    fn host_shows_what_the_percentage_is_of() {
        let mut app = app();
        let system = app.system.as_ref().unwrap();
        let cpu = format!("{} cores", cores_used(system.cpu, system.cores.len()));
        let mem = bytes_used(system.mem_used, system.mem_total);
        for (width, height, is_shown) in [(160, 8, true), (110, 8, true), (60, 8, false)] {
            let screen = render(&mut app, width, height);
            let row = |label: &str| screen.iter().find(|row| row.contains(label)).unwrap();
            assert_eq!(row("CPU  ").contains(&cpu), is_shown, "{screen:#?}");
            assert_eq!(row("MEM  ").contains(&mem), is_shown, "{screen:#?}");
        }
    }

    #[test]
    fn containers_show_their_limits() {
        let mut app = app();
        let key = app.visible_containers()[0].key.clone();
        let stats = ContainerStats {
            cpu: 50.0,
            online_cpus: 4,
            cpu_limit: 1.5,
            mem: 100 << 20,
            mem_limit: 512 << 20,
            ..Default::default()
        };
        app.on_event(crate::event::Event::Stats { key, stats });
        for (width, height, cores, mem) in [
            (130, 8, true, true),
            (110, 8, true, true),
            (60, 8, false, true),
            (150, 2, true, true),
            (160, 40, true, true),
        ] {
            let screen = render(&mut app, width, height).join("\n");
            assert_eq!(screen.contains("0.5/1.5"), cores, "{screen}");
            assert_eq!(screen.contains("100M/512M"), mem, "{screen}");
        }
    }

    #[test]
    fn unavailable_traffic_is_not_shown_as_zero() {
        let mut app = app();
        let key = app.visible_containers()[0].key.clone();
        for (net, expected) in [(None, "-"), (Some(0.0), "0B/s")] {
            let stats = ContainerStats {
                net_rx: net,
                net_tx: net,
                ..Default::default()
            };
            let key = key.clone();
            app.on_event(crate::event::Event::Stats { key, stats });
            for (width, height) in [(240, 8), (200, 42)] {
                let screen = render(&mut app, width, height);
                let header = screen.iter().find(|row| row.contains("CPU%")).unwrap();
                let end = header.find("NET").map(|at| header[..at].chars().count());
                let row = screen.iter().find(|row| row.contains("● web")).unwrap();
                let cell: String = row.chars().skip(end.unwrap() - 3).take(7).collect();
                assert_eq!(cell.trim(), expected, "{row}");
            }
        }
    }

    #[test]
    fn name_column_is_as_wide_as_the_names() {
        let mut app = app();
        for (width, height) in [(145, 8), (210, 8), (150, 42), (200, 42)] {
            let screen = render(&mut app, width, height);
            let row = screen.iter().find(|row| row.contains("CPU%")).unwrap();
            let name = row.split("NAME").nth(1).unwrap().split("CPU%").next();
            assert!(name.unwrap().chars().count() <= 8, "{row}");
        }
        let long = "a-very-long-container-name";
        let mut summary = app.visible_containers()[0].summary.clone();
        summary.name = long.into();
        let containers = vec![summary];
        app.on_event(crate::event::Event::Containers {
            host: 0,
            containers,
        });
        for (width, height) in [(210, 8), (200, 42)] {
            assert!(render(&mut app, width, height).join("\n").contains(long));
        }
        let narrow = render(&mut app, 145, 8).join("\n");
        assert!(
            narrow.contains("a-very-long-c") && narrow.contains("CORES"),
            "{narrow}"
        );
    }

    #[test]
    fn full_screen_is_used_when_the_pane_is_tall() {
        let mut app = app();
        render(&mut app, 160, 19);
        assert!(app.is_dock);
        render(&mut app, 160, 20);
        assert!(!app.is_dock);
    }

    #[test]
    fn graph_is_a_line_interpolated_between_samples() {
        let app = app();
        let points = vec![(-30.0, 0.0), (0.0, 100.0)];
        assert_eq!(line_graph(&points, &app, (4, 1), 100.0), ["  ⡠⠊"]);
        let flat = vec![(-60.0, 0.0), (0.0, 0.0)];
        assert_eq!(line_graph(&flat, &app, (3, 2), 100.0), ["   ", "⣀⣀⣀"]);
    }
}
