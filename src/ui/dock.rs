//! ターミナル下部の低いペインで、常に表示しておくための画面。

use std::{collections::VecDeque, time::Instant};

use super::*;
use crate::docker::ContainerStats;

const MAX_HEIGHT: u16 = 19;
const MIN_WIDTH: u16 = 50;
const STRIP_HEIGHT: u16 = 2;
const HOST_WIDTH: u16 = 38;
const NARROW_HOST_WIDTH: u16 = 24;
const THREE_COLUMNS_WIDTH: u16 = 110;
const HISTORY_WIDTH: u16 = 14;
const STRIP_SPARK_WIDTH: usize = 14;
const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

pub fn fits(area: Rect) -> bool {
    area.height <= MAX_HEIGHT && area.width >= MIN_WIDTH
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    if matches!(app.modal, Some(Modal::Help)) {
        draw_help(frame, area);
        return;
    }
    if let Some(logs) = &app.logs {
        let [title, lines] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        frame.render_widget(logs_title(logs), title);
        draw_log_lines(frame, logs, lines);
    } else if area.height <= STRIP_HEIGHT {
        app.areas = Vec::new();
        draw_strip(frame, app, area);
    } else {
        draw_columns(frame, app, area);
    }
    draw_prompt(frame, app, area);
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
        let has_three = area.width >= THREE_COLUMNS_WIDTH;
        let host_width = if has_three {
            HOST_WIDTH
        } else {
            NARROW_HOST_WIDTH
        };
        let [lists, separator, host] = Layout::horizontal([
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(host_width),
        ])
        .areas(area);
        draw_separator(frame, separator);
        draw_host(frame, app, host);
        app.areas = if has_three && app.has_docker() {
            let [containers, separator, processes] = Layout::horizontal([
                Constraint::Percentage(54),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .areas(lists);
            draw_separator(frame, separator);
            vec![
                (Panel::Containers, containers),
                (Panel::Processes, processes),
            ]
        } else {
            vec![(app.focus, lists)]
        };
    }
    for (panel, area) in app.areas.clone() {
        let offset = match panel {
            Panel::Containers => draw_containers(frame, app, area),
            _ => draw_processes(frame, app, area),
        };
        app.first_rows.insert(panel, offset);
    }
}

fn draw_separator(frame: &mut Frame, area: Rect) {
    let lines = vec![Line::from("│").fg(MUTED); area.height as usize];
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_containers(frame: &mut Frame, app: &App, area: Rect) -> usize {
    let rows = app.visible_containers();
    if rows.is_empty() {
        let errors = app.hosts.iter().find_map(|host| match &host.status {
            HostStatus::Down(error) => Some(format!("{}: {error}", host.name).fg(Color::Red)),
            _ => None,
        });
        let text = errors.unwrap_or_else(|| "no running containers".fg(MUTED));
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), area);
        return 0;
    }
    let list = (
        app.container_list.sort,
        app.container_list.selection.index(),
    );
    let columns = container_columns(app.hosts.len() > 1);
    draw_table(frame, app, area, Block::new(), &columns, &rows, list)
}

fn container_columns(has_many_hosts: bool) -> Vec<Column<Container>> {
    let mut columns = super::container_columns(has_many_hosts);
    columns.retain(|c| matches!(c.label, "NAME" | "CPU%" | "MEM" | "HOST"));
    columns.insert(
        3,
        Column {
            label: "NET",
            width: Constraint::Length(8),
            sort: None,
            right: true,
            min_width: 44,
            cell: |_, c| stat_cell(c, |s| rate(s.net_rx + s.net_tx)),
        },
    );
    columns.insert(
        4,
        Column {
            label: "CPU HISTORY",
            width: Constraint::Length(HISTORY_WIDTH),
            sort: None,
            right: false,
            min_width: 54,
            cell: |app, c| {
                let is_linked = app.linked.as_ref() == Some(&c.key);
                let color = if is_linked { LINKED } else { MUTED };
                Cell::new(container_spark(app, &c.history, HISTORY_WIDTH as usize)).fg(color)
            },
        },
    );
    columns
}

/// 1コア分を下限の目盛りにして、負荷の低いコンテナの細かな揺れを大きく見せない。
fn container_spark(
    app: &App,
    history: &VecDeque<(Instant, ContainerStats)>,
    width: usize,
) -> String {
    let values = history.iter().map(|(at, stats)| (*at, stats.cpu));
    spark(
        &to_points(values, latest(app), app.window as f64),
        app,
        width,
        100.0,
    )
}

/// 目盛りの上限は、期間内の最大値と`floor`の大きいほうにする。
fn spark(points: &Points, app: &App, width: usize, floor: f64) -> String {
    let window = app.window as f64;
    let mut buckets = vec![None::<f64>; width];
    for (x, y) in points {
        let position = ((x + window) / window * width as f64) as usize;
        let bucket = &mut buckets[position.min(width - 1)];
        *bucket = Some(bucket.map_or(*y, |max| max.max(*y)));
    }
    let peak = points.iter().map(|(_, y)| *y).fold(floor, f64::max);
    // 計測間隔が1マスより長いと隙間ができるため、直前の値で埋める
    let mut previous = None;
    buckets
        .into_iter()
        .map(|bucket| {
            previous = bucket.or(previous);
            previous.map_or(' ', |value| {
                BARS[((value / peak * BARS.len() as f64) as usize).min(BARS.len() - 1)]
            })
        })
        .collect()
}

fn draw_processes(frame: &mut Frame, app: &App, area: Rect) -> usize {
    let selected = app.process_list.selection.index();
    let name = app.linked_container().map(|c| c.summary.name.clone());
    match app.top_fallback() {
        Some(Ok(top)) => {
            let top = compact_top(top);
            let offset = draw_top(frame, app, &top, Block::new(), area, selected);
            if let Some(name) = name {
                draw_owner(frame, area, &name);
            }
            offset
        }
        Some(Err(error)) => {
            let message = Paragraph::new(format!("docker top: {error}")).fg(Color::Red);
            frame.render_widget(message.wrap(Wrap { trim: true }), area);
            0
        }
        None => {
            let rows = app.visible_processes();
            let is_loading = rows.is_empty() && app.process_list.filter.is_empty();
            if let Some(name) = name.as_ref().filter(|_| is_loading) {
                let line = Line::from(vec![name.clone().fg(LINKED), " loading…".fg(MUTED)]);
                frame.render_widget(line, area);
                return 0;
            }
            let mut columns = process_columns();
            columns.retain(|c| matches!(c.label, "PID" | "NAME" | "CPU%" | "MEM" | "COMMAND"));
            for column in &mut columns {
                column.min_width = if column.label == "NAME" { 60 } else { 0 };
            }
            let list = (app.process_list.sort, selected);
            let offset = draw_table(frame, app, area, Block::new(), &columns, &rows, list);
            if let Some(name) = name {
                draw_owner(frame, area, &name);
            }
            offset
        }
    }
}

/// どのコンテナのプロセスかを、見出し行の右端に示す。
fn draw_owner(frame: &mut Frame, area: Rect, name: &str) {
    const OTHER_HEADERS_WIDTH: u16 = 33;
    let name = Line::from(format!(" {name}")).fg(LINKED).bold();
    let width = (name.width() as u16).min(area.width.saturating_sub(OTHER_HEADERS_WIDTH));
    let label = Rect::new(area.right() - width, area.y, width, area.height.min(1));
    frame.render_widget(name, label);
}

/// `ps -ef`の既定の列は狭いペインに収まらないため、PIDとコマンドを残す。
fn compact_top(top: &TopTable) -> TopTable {
    let kept: Vec<_> = (0..top.titles.len())
        .filter(|i| {
            let title = top.titles[*i].as_str();
            matches!(title, "PID" | "%CPU" | "MEM" | "TIME") || i + 1 == top.titles.len()
        })
        .collect();
    let pick = |row: &Vec<String>| kept.iter().filter_map(|i| row.get(*i).cloned()).collect();
    TopTable {
        titles: pick(&top.titles),
        rows: top.rows.iter().map(pick).collect(),
    }
}

struct Metric {
    label: &'static str,
    value: String,
    color: Color,
    spark: Option<(Points, f64)>,
}

fn metrics(app: &App) -> Vec<Metric> {
    let Some(system) = &app.system else {
        return Vec::new();
    };
    let last = |points: &Points| points.last().map_or(0.0, |(_, y)| *y);
    let usage = |label, points: Points| Metric {
        label,
        value: format!("{:.0}%", last(&points)),
        color: usage_color(last(&points)),
        spark: Some((points, 100.0)),
    };
    let flow = |label, points: Points| Metric {
        label,
        value: rate(last(&points)),
        color: Color::Green,
        spark: Some((points, 1024.0 * 1024.0)),
    };
    let mut metrics = vec![
        usage("CPU", points(app, |s| s.cpu)),
        usage("MEM", points(app, |s| s.mem)),
        flow("NET", points(app, |s| s.net_rx + s.net_tx)),
        flow("DISK", points(app, |s| s.disk_read + s.disk_write)),
        Metric {
            label: "LOAD",
            value: format!("{:.1}/{}", system.load[0], system.cores.len()),
            color: usage_color(system.load[0] / system.cores.len().max(1) as f64 * 100.0),
            spark: None,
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
            color: usage_color(used),
            spark: None,
        });
    }
    if let Some((_, celsius)) = system.temps.first() {
        metrics.push(Metric {
            label: "TEMP",
            value: format!("{celsius:.0}°C"),
            color: usage_color(*celsius as f64),
            spark: None,
        });
    }
    metrics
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
    let alert = alert_line(app);
    let rows = (area.height as usize).saturating_sub(alert.is_some() as usize);
    let spark_width = area.width.saturating_sub(15) as usize;
    let mut lines: Vec<Line> = metrics(app)
        .into_iter()
        .take(rows)
        .map(|metric| {
            let mut spans = vec![
                format!("{:<5}", metric.label).fg(MUTED),
                format!("{:>8}  ", metric.value).fg(metric.color),
            ];
            if let Some((points, floor)) = metric.spark {
                spans.push(spark(&points, app, spark_width, floor).fg(metric.color));
            }
            Line::from(spans)
        })
        .collect();
    lines.extend(alert);
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_strip(frame: &mut Frame, app: &App, area: Rect) {
    let mut host = Vec::new();
    for metric in metrics(app) {
        host.push(format!("{} ", metric.label).fg(MUTED));
        host.push(format!("{} ", metric.value).fg(metric.color));
        if let Some((points, floor)) = metric.spark.filter(|_| area.height > 1) {
            host.push(spark(&points, app, STRIP_SPARK_WIDTH, floor).fg(metric.color));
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
        containers.push(format!("{}   ", bytes(stats.mem)).fg(MUTED));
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
        assert!(find("nginx") < find("MEM"));
    }

    #[test]
    fn full_screen_is_used_when_the_pane_is_tall() {
        let mut app = app();
        render(&mut app, 160, 19);
        assert!(app.is_dock);
        render(&mut app, 160, 20);
        assert!(!app.is_dock);
        assert_eq!(app.linked, None);
    }

    #[test]
    fn spark_scales_to_the_window_and_fills_gaps() {
        let app = app();
        let points = vec![(-45.0, 0.0), (0.0, 100.0)];
        assert_eq!(spark(&points, &app, 4, 100.0), " ▁▁█");
    }
}
