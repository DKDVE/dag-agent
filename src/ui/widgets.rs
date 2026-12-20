//! Drawing: the DAG panel, the output panel and the status bar.

use std::time::Duration;

use ascii_dag::DAG;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use super::{App, Mode, NodeRun, NodeStatus, RunResult};
use dag_agent::config::NodeSpec;

const KEYS: &str =
    "r run  R replay  v plan  d diff  e edit  ↑↓ node  j/k PgUp/PgDn scroll  Esc back  q quit";

/// Draws the whole UI, and limits the scroll position to the text being shown.
pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let [panels, status] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).areas(frame.area());
    let [dag, output] =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(panels);

    draw_dag(frame, dag, app);
    match app.runs.as_slice() {
        [.., before, after] if app.mode == Mode::Diff => {
            let (before, after) = (before.clone(), after.clone());
            draw_diff(frame, output, app, &before, &after);
        }
        _ => draw_output(frame, output, app),
    }
    draw_status(frame, status, app);
}

fn draw_dag(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered().title(" Pipeline ");
    let inner = block.inner(area);
    let (lines, selected) = dag_lines(&app.dag.nodes, &app.nodes, app.selected_node);

    // Scroll just far enough to keep the selected node in view.
    let scroll = |end: usize, size: u16| {
        let hidden = end.saturating_sub(usize::from(size));
        u16::try_from(hidden).unwrap_or(u16::MAX)
    };
    let offset = (
        scroll(selected.line + 1, inner.height),
        scroll(selected.end, inner.width),
    );
    frame.render_widget(Paragraph::new(lines).block(block).scroll(offset), area);
}

/// Position of the selected node within the drawn graph.
#[derive(Debug, Default, PartialEq, Eq)]
struct Selected {
    line: usize,
    /// Column after the node's last character.
    end: usize,
}

/// Lays out the graph, with each node in the color of its status.
fn dag_lines(
    specs: &[NodeSpec],
    runs: &[NodeRun],
    selected: usize,
) -> (Vec<Line<'static>>, Selected) {
    let labels: Vec<String> = runs.iter().map(node_label).collect();
    let nodes: Vec<(usize, &str)> = labels.iter().map(String::as_str).enumerate().collect();
    let edges: Vec<(usize, usize)> = specs
        .iter()
        .enumerate()
        .flat_map(|(consumer, spec)| {
            let producers = spec.inputs.iter();
            producers
                .filter_map(|id| specs.iter().position(|spec| spec.id == *id))
                .map(move |producer| (producer, consumer))
        })
        .collect();
    let layout = DAG::from_edges(&nodes, &edges).compute_layout();

    let mut position = Selected::default();
    let lines = layout
        .render_scanline()
        .lines()
        .enumerate()
        .map(|(y, text)| {
            let mut on_line: Vec<_> = layout.nodes().iter().filter(|node| node.y == y).collect();
            on_line.sort_by_key(|node| node.x);

            let mut chars = text.chars();
            let mut column = 0;
            let mut spans = Vec::new();
            for node in on_line {
                let gap: String = chars.by_ref().take(node.x - column).collect();
                let label: String = chars.by_ref().take(node.width).collect();
                column = node.x + node.width;

                let status = runs.get(node.id).map_or(NodeStatus::Pending, |n| n.status);
                let mut style = Style::new().fg(status_color(status));
                if node.id == selected {
                    style = style.add_modifier(Modifier::BOLD | Modifier::REVERSED);
                    position = Selected {
                        line: y,
                        end: column,
                    };
                }
                spans.push(Span::raw(gap).dark_gray());
                spans.push(Span::styled(label, style));
            }
            spans.push(Span::raw(chars.collect::<String>()).dark_gray());
            Line::from(spans)
        })
        .collect();
    (lines, position)
}

fn status_color(status: NodeStatus) -> Color {
    match status {
        NodeStatus::Pending => Color::Gray,
        NodeStatus::Running => Color::Yellow,
        NodeStatus::Done => Color::Green,
        NodeStatus::Failed => Color::Red,
    }
}

/// Returns `<id>  <status>  <duration>`, followed by `  ↻<n>` once the node
/// has been retried. Status and duration have a fixed width, so the graph
/// keeps its shape while they change.
fn node_label(node: &NodeRun) -> String {
    let duration = node.elapsed().map_or_else(|| "-".into(), format_duration);
    let mut label = format!(
        "{}  {:<7}  {duration:>6}",
        node.node_id,
        node.status.label()
    );
    if node.retries > 0 {
        label.push_str(&format!("  ↻{}", node.retries));
    }
    label
}

fn format_duration(duration: Duration) -> String {
    match duration.as_secs() {
        0 => format!("{}ms", duration.as_millis()),
        secs @ 1..60 => format!("{secs}.{}s", duration.subsec_millis() / 100),
        secs => format!("{}m{:02}s", secs / 60, secs % 60),
    }
}

fn draw_output(frame: &mut Frame, area: Rect, app: &mut App) {
    let (title, text) = if let Some(notice) = &app.notice {
        (notice.title.clone(), Text::raw(clean(&notice.text)))
    } else if let (Some(spec), Some(run)) = (
        app.dag.nodes.get(app.selected_node),
        app.nodes.get(app.selected_node),
    ) {
        (spec.id.clone(), node_text(spec, run))
    } else {
        (
            "Output".into(),
            Text::raw("The pipeline has no nodes. Press e to edit it."),
        )
    };

    let block = Block::bordered().title(format!(" {title} "));
    let inner = block.inner(area);
    let lines: Vec<Line> = text
        .lines
        .iter()
        .flat_map(|line| {
            let content: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            wrap(&content, inner.width)
                .into_iter()
                .map(|part| Line::styled(part, line.style))
                .collect::<Vec<_>>()
        })
        .collect();
    limit_scroll(app, lines.len(), inner.height);
    let visible: Vec<Line> = lines.into_iter().skip(app.scroll).take(app.page).collect();
    frame.render_widget(Paragraph::new(visible).block(block), area);
}

/// Returns the selected node's system prompt, input and output, with its
/// retry count above the output once it has been retried, and the fallback
/// provider that served it, if one did.
fn node_text(spec: &NodeSpec, run: &NodeRun) -> Text<'static> {
    let heading = |text: &'static str| Line::from(text).style(Style::new().cyan().bold());
    let (output_heading, output) = match (run.status, &run.output) {
        (NodeStatus::Failed, Some(error)) => ("Error", error.as_str()),
        (_, Some(output)) => ("Output", output.as_str()),
        (NodeStatus::Running, None) => ("Output", "(waiting for a response)"),
        (_, None) => ("Output", "(not run yet)"),
    };
    let input = run.input.as_deref().unwrap_or("(not run yet)");

    let mut text = Text::default();
    for (title, body) in [
        ("System prompt", spec.agent.preamble.as_str()),
        ("Input", input),
    ] {
        text.push_line(heading(title));
        text.extend(Text::raw(clean(body)));
        text.push_line("");
    }
    if run.retries > 0 {
        text.push_line(format!("Retries: {}", run.retries));
        text.push_line("");
    }
    if let Some(provider) = &run.served_by {
        text.push_line(format!("Served by: {provider} (fallback)"));
        text.push_line("");
    }
    text.push_line(heading(output_heading));
    text.extend(Text::raw(clean(output)));
    text.push_line("");
    text
}

fn draw_diff(frame: &mut Frame, area: Rect, app: &mut App, before: &RunResult, after: &RunResult) {
    let [left, right] = Layout::horizontal([Constraint::Fill(1); 2]).areas(area);
    let node_id = app.dag.nodes.get(app.selected_node).map(|node| &node.id);
    let output = |run: &RunResult| {
        let output = node_id.and_then(|id| run.output(id));
        clean(output.unwrap_or("(this node was not part of the run)"))
    };
    let title = |number: usize, run: &RunResult| {
        let kind = if run.replay { "replay" } else { "live" };
        let id = node_id.map_or("", String::as_str);
        format!(" {id}: run {number} ({kind}) ")
    };
    let (before_text, after_text) = (output(before), output(after));
    let left_block = Block::bordered().title(title(app.runs.len() - 1, before));
    let right_block = Block::bordered().title(title(app.runs.len(), after));
    let (left_width, right_width) = (left_block.inner(left).width, right_block.inner(right).width);

    let mut left_lines = Vec::new();
    let mut right_lines = Vec::new();
    for row in diff_rows(&before_text, &after_text) {
        let (left_style, right_style) = if row.changed {
            (
                Style::new().black().on_red(),
                Style::new().black().on_green(),
            )
        } else {
            (Style::new(), Style::new())
        };
        for (side, width, style, lines) in [
            (row.before, left_width, left_style, &mut left_lines),
            (row.after, right_width, right_style, &mut right_lines),
        ] {
            let parts = side.map(|line| wrap(line, width)).unwrap_or_default();
            lines.extend(parts.into_iter().map(|part| Line::styled(part, style)));
        }
        // Keep both sides of a row level when one wraps onto more lines.
        let height = left_lines.len().max(right_lines.len());
        left_lines.resize(height, Line::default());
        right_lines.resize(height, Line::default());
    }

    limit_scroll(app, left_lines.len(), left_block.inner(left).height);
    for (lines, block, area) in [
        (left_lines, left_block, left),
        (right_lines, right_block, right),
    ] {
        let visible: Vec<Line> = lines.into_iter().skip(app.scroll).take(app.page).collect();
        frame.render_widget(Paragraph::new(visible).block(block), area);
    }
}

/// One row of a side-by-side comparison. A side without a line is `None`.
#[derive(Debug, PartialEq, Eq)]
struct DiffRow<'a> {
    before: Option<&'a str>,
    after: Option<&'a str>,
    changed: bool,
}

/// Aligns the lines of two texts by their longest common subsequence.
fn diff_rows<'a>(before: &'a str, after: &'a str) -> Vec<DiffRow<'a>> {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    // common[i][j] is the length of the subsequence shared by a[i..] and b[j..].
    let mut common = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i][j] = if a[i] == b[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }

    let mut rows = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        // Collect the changed lines up to the next shared one, then pair them up.
        let (start_i, start_j) = (i, j);
        while (i < a.len() || j < b.len()) && !(i < a.len() && j < b.len() && a[i] == b[j]) {
            if j == b.len() || (i < a.len() && common[i + 1][j] >= common[i][j + 1]) {
                i += 1;
            } else {
                j += 1;
            }
        }
        let (removed, added) = (&a[start_i..i], &b[start_j..j]);
        rows.extend((0..removed.len().max(added.len())).map(|k| DiffRow {
            before: removed.get(k).copied(),
            after: added.get(k).copied(),
            changed: true,
        }));
        if i < a.len() && j < b.len() {
            rows.push(DiffRow {
                before: Some(a[i]),
                after: Some(b[j]),
                changed: false,
            });
            i += 1;
            j += 1;
        }
    }
    rows
}

fn limit_scroll(app: &mut App, lines: usize, height: u16) {
    app.page = usize::from(height);
    app.scroll = app.scroll.min(lines.saturating_sub(app.page));
}

/// Replaces tabs, which ratatui does not draw, with spaces.
fn clean(text: &str) -> String {
    text.replace('\t', "    ")
}

/// Splits a line into parts at most `width` columns wide, after spaces where
/// possible. ratatui can wrap text too, but does not say into how many lines,
/// which is needed to limit scrolling.
fn wrap(line: &str, width: u16) -> Vec<String> {
    let width = usize::from(width.max(1));
    let mut parts = Vec::new();
    let mut rest = line;
    loop {
        let mut used = 0;
        let mut after_space = None;
        let mut split = None;
        for (i, c) in rest.char_indices() {
            let end = i + c.len_utf8();
            used += Span::raw(&rest[i..end]).width();
            // A space that does not fit may hang over the edge, unseen.
            if c == ' ' {
                after_space = Some(end);
            } else if used > width {
                // Always take at least one character, however wide.
                split = Some(after_space.unwrap_or(if i == 0 { end } else { i }));
                break;
            }
        }
        match split {
            Some(at) if at < rest.len() => {
                parts.push(rest[..at].to_owned());
                rest = &rest[at..];
            }
            _ => {
                parts.push(rest.to_owned());
                return parts;
            }
        }
    }
}

fn draw_status(frame: &mut Frame, area: Rect, app: &App) {
    let kind = match (app.mode, app.replay) {
        (Mode::Running | Mode::Done, true) => " (replay)",
        (Mode::Running | Mode::Done, false) => " (live)",
        _ => "",
    };
    let status = Line::from(vec![
        Span::raw(format!(" {}{kind} ", app.mode.label())).reversed(),
        Span::raw(format!("  runs: {}  ", app.runs.len())),
        Span::raw(app.message.as_str()),
    ]);
    let text = Text::from(vec![status, Line::from(KEYS).dark_gray()]);
    frame.render_widget(Paragraph::new(text), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use dag_agent::config::{AgentSpec, NodeBudget};

    fn node(id: &str, inputs: &[&str]) -> NodeSpec {
        NodeSpec {
            id: id.into(),
            agent: AgentSpec {
                model: "openai:auto".into(),
                preamble: "p".into(),
                tools: vec![],
                providers: vec![],
                model_overrides: Default::default(),
            },
            inputs: inputs.iter().map(|&input| input.into()).collect(),
            budget: NodeBudget::default(),
        }
    }

    /// In a diamond with a skip-level edge, every label is drawn in one piece
    /// and in the color of its own status.
    #[test]
    fn nodes_are_colored_by_status() {
        let specs = [
            node("merge", &["left", "right", "root"]),
            node("left", &["root"]),
            node("right", &["root"]),
            node("root", &[]),
        ];
        let statuses = [
            NodeStatus::Pending,
            NodeStatus::Running,
            NodeStatus::Failed,
            NodeStatus::Done,
        ];
        let runs: Vec<NodeRun> = specs
            .iter()
            .zip(statuses)
            .map(|(spec, status)| NodeRun {
                status,
                ..NodeRun::pending(&spec.id)
            })
            .collect();

        let (lines, selected) = dag_lines(&specs, &runs, 0);
        let colored: Vec<(&str, Option<Color>)> = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter(|span| span.content.starts_with('['))
            .map(|span| (span.content.as_ref(), span.style.fg))
            .collect();
        assert_eq!(colored.len(), 4, "{colored:?}");
        for (run, color) in runs
            .iter()
            .zip([Color::Gray, Color::Yellow, Color::Red, Color::Green])
        {
            let label = format!("[{}]", node_label(run));
            assert!(
                colored.contains(&(label.as_str(), Some(color))),
                "{label} {colored:?}"
            );
        }
        let merge = lines[selected.line].to_string();
        assert!(merge.contains("[merge"), "{merge}");
    }

    #[test]
    fn empty_graph_is_drawn() {
        assert_eq!(dag_lines(&[], &[], 0).1, Selected::default());
    }

    #[test]
    fn durations_are_short() {
        let format = |ms| format_duration(Duration::from_millis(ms));
        assert_eq!(format(999), "999ms");
        assert_eq!(format(1_250), "1.2s");
        assert_eq!(format(59_999), "59.9s");
        assert_eq!(format(61_000), "1m01s");
    }

    #[test]
    fn wrap_prefers_spaces_and_keeps_all_text() {
        assert_eq!(wrap("one two three", 7), ["one two ", "three"]);
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrap("日本語", 4), ["日本", "語"]);
        assert_eq!(wrap("日本", 1), ["日", "本"]);
        assert_eq!(wrap("", 5), [""]);
    }

    #[test]
    fn diff_aligns_shared_lines() {
        let row = |before, after, changed| DiffRow {
            before,
            after,
            changed,
        };
        assert_eq!(
            diff_rows("same\nold\nend", "same\nnew\nextra\nend"),
            [
                row(Some("same"), Some("same"), false),
                row(Some("old"), Some("new"), true),
                row(None, Some("extra"), true),
                row(Some("end"), Some("end"), false),
            ]
        );
        assert!(diff_rows("a\nb", "a\nb").iter().all(|row| !row.changed));
        assert_eq!(diff_rows("", "a"), [row(None, Some("a"), true)]);
    }
}
