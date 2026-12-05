//! DOM-independent presentation model of the search status page: graph layout, sparklines,
//! freshness and link handling. Kept native so it is unit-tested without a browser.

use newvolim_search_status::{EvidenceGraph, RunState};

pub const NODE_RADIUS: f64 = 13.0;
const MARGIN_X: f64 = 34.0;
const MARGIN_TOP: f64 = 34.0;
const MARGIN_BOTTOM: f64 = 26.0;
const COLUMN_DX: f64 = 54.0;
const ROW_DY: f64 = 46.0;

#[derive(Clone, Debug, PartialEq)]
pub struct LaidOutNode {
    pub index: usize,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LaidOutEdge {
    pub index: usize,
    /// SVG path data.
    pub path: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupLabel {
    pub label: String,
    pub x: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphLayout {
    pub width: f64,
    pub height: f64,
    pub nodes: Vec<LaidOutNode>,
    /// Edges whose endpoints exist, in document order.
    pub edges: Vec<LaidOutEdge>,
    pub groups: Vec<GroupLabel>,
    /// Edge kinds in order of first appearance (styles are assigned by this order).
    pub kinds: Vec<String>,
}

/// Lay the graph out in columns by node group (the writer's layout hint, e.g. a layer index), in
/// order of first appearance, or on a circle when no node has a group.
pub fn layout_graph(graph: &EvidenceGraph) -> GraphLayout {
    let mut kinds: Vec<String> = Vec::new();
    for e in &graph.edges {
        if !kinds.contains(&e.kind) {
            kinds.push(e.kind.clone());
        }
    }
    if graph.nodes.is_empty() {
        return GraphLayout {
            kinds,
            ..GraphLayout::default()
        };
    }
    let grouped = graph.nodes.iter().any(|n| n.group.is_some());
    let mut positions: Vec<(f64, f64)> = Vec::with_capacity(graph.nodes.len());
    let mut columns: Vec<usize> = Vec::with_capacity(graph.nodes.len());
    let mut groups: Vec<GroupLabel> = Vec::new();
    let (width, height);
    if grouped {
        let mut names: Vec<String> = Vec::new();
        let mut rows: Vec<usize> = Vec::new();
        for n in &graph.nodes {
            let g = n.group.clone().unwrap_or_default();
            let col = match names.iter().position(|x| *x == g) {
                Some(c) => c,
                None => {
                    names.push(g);
                    rows.push(0);
                    names.len() - 1
                }
            };
            let row = rows[col];
            rows[col] += 1;
            columns.push(col);
            positions.push((
                MARGIN_X + col as f64 * COLUMN_DX,
                MARGIN_TOP + row as f64 * ROW_DY,
            ));
        }
        let max_rows = rows.iter().copied().max().unwrap_or(1).max(1);
        width = 2.0 * MARGIN_X + (names.len().saturating_sub(1)) as f64 * COLUMN_DX;
        height = MARGIN_TOP + (max_rows - 1) as f64 * ROW_DY + NODE_RADIUS + MARGIN_BOTTOM;
        groups = names
            .into_iter()
            .enumerate()
            .map(|(c, label)| GroupLabel {
                label,
                x: MARGIN_X + c as f64 * COLUMN_DX,
            })
            .collect();
    } else {
        let n = graph.nodes.len() as f64;
        let radius = (n * 40.0 / std::f64::consts::TAU).max(70.0);
        let center = radius + MARGIN_X;
        for i in 0..graph.nodes.len() {
            let a = std::f64::consts::TAU * i as f64 / n - std::f64::consts::FRAC_PI_2;
            positions.push((center + radius * a.cos(), center + radius * a.sin()));
            columns.push(0);
        }
        width = 2.0 * center;
        height = 2.0 * center;
    }
    let index_of = |id: &str| graph.nodes.iter().position(|n| n.id == id);
    let mut edges = Vec::new();
    for (index, e) in graph.edges.iter().enumerate() {
        let (Some(a), Some(b)) = (index_of(&e.a), index_of(&e.b)) else {
            continue;
        };
        let (x1, y1) = positions[a];
        let (x2, y2) = positions[b];
        let path = if a == b {
            format!("M {x1:.1} {:.1} a 9 9 0 1 1 0.1 0", y1 - NODE_RADIUS)
        } else if grouped && columns[a] == columns[b] {
            // same column: bulge to the right so the arc does not pass through the nodes between
            let span = (y2 - y1).abs() / ROW_DY;
            let cx = x1 + 18.0 + 10.0 * span;
            format!(
                "M {x1:.1} {y1:.1} Q {cx:.1} {:.1} {x2:.1} {y2:.1}",
                (y1 + y2) / 2.0
            )
        } else if grouped && columns[a].abs_diff(columns[b]) > 1 {
            // long jump: bow upwards, more for longer jumps
            let lift = 14.0 * columns[a].abs_diff(columns[b]) as f64;
            format!(
                "M {x1:.1} {y1:.1} Q {:.1} {:.1} {x2:.1} {y2:.1}",
                (x1 + x2) / 2.0,
                (y1 + y2) / 2.0 - lift
            )
        } else {
            format!("M {x1:.1} {y1:.1} L {x2:.1} {y2:.1}")
        };
        edges.push(LaidOutEdge { index, path });
    }
    GraphLayout {
        width,
        height,
        nodes: positions
            .into_iter()
            .enumerate()
            .map(|(index, (x, y))| LaidOutNode { index, x, y })
            .collect(),
        edges,
        groups,
        kinds,
    }
}

/// Dash pattern for an edge kind (first kind solid).
pub fn dash_for_kind(kinds: &[String], kind: &str) -> &'static str {
    match kinds.iter().position(|k| k == kind) {
        Some(0) | None => "",
        Some(1) => "5 3",
        Some(2) => "1.5 3",
        _ => "8 3 2 3",
    }
}

/// Edge width from confidence (0..1): thin when unknown or weak.
pub fn edge_width(confidence: Option<f64>) -> f64 {
    1.5 + 3.0 * confidence.unwrap_or(0.0).clamp(0.0, 1.0)
}

/// Polyline points for a sparkline in a `width` x `height` box, and the value range shown.
pub fn sparkline(points: &[(f64, f64)], width: f64, height: f64) -> (String, f64, f64) {
    if points.is_empty() {
        return (String::new(), 0.0, 0.0);
    }
    let t0 = points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let t1 = points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let v0 = points
        .iter()
        .map(|p| p.1)
        .fold(f64::INFINITY, f64::min)
        .min(0.0);
    let v1 = points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    let dt = (t1 - t0).max(1e-9);
    let dv = (v1 - v0).max(1e-9);
    let mut s = String::new();
    if points.len() == 1 {
        let y = height - (points[0].1 - v0) / dv * height;
        s = format!("0,{y:.1} {width:.1},{y:.1}");
    } else {
        for (t, v) in points {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&format!(
                "{:.1},{:.1}",
                (t - t0) / dt * width,
                height - (v - v0) / dv * height
            ));
        }
    }
    (s, v0, v1)
}

/// Compact number for cards: integers without decimals, otherwise up to 3 significant decimals.
pub fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return "–".into();
    }
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let a = v.abs();
    if a >= 100.0 {
        format!("{v:.0}")
    } else if a >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.3}")
    }
}

pub fn format_duration(seconds: f64) -> String {
    let s = seconds.max(0.0);
    if s < 60.0 {
        format!("{s:.0} s")
    } else if s < 3600.0 {
        format!("{} min {} s", (s / 60.0) as u64, (s % 60.0) as u64)
    } else if s < 86_400.0 {
        format!(
            "{} h {} min",
            (s / 3600.0) as u64,
            ((s % 3600.0) / 60.0) as u64
        )
    } else {
        format!(
            "{} d {} h",
            (s / 86_400.0) as u64,
            ((s % 86_400.0) / 3600.0) as u64
        )
    }
}

pub fn format_age(seconds: f64) -> String {
    let s = seconds.max(0.0);
    if s < 5.0 {
        "just now".into()
    } else if s < 60.0 {
        format!("{s:.0} s ago")
    } else if s < 3600.0 {
        format!("{} min ago", (s / 60.0) as u64)
    } else if s < 86_400.0 {
        format!("{} h ago", (s / 3600.0) as u64)
    } else {
        format!("{} d ago", (s / 86_400.0) as u64)
    }
}

/// Whether the page is looking at a running manager or at the last state it left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Freshness {
    /// The manager is up and wrote recently.
    Live,
    /// The state says running, but nothing was written for a while (the manager may have died).
    Silent { seconds: f64 },
    /// Finished, parked or failed: the page shows the last known state.
    Stopped,
}

/// A live manager that has not written for this long is reported as silent.
pub const SILENT_AFTER_S: f64 = 180.0;

pub fn freshness(state: RunState, updated: f64, now: f64) -> Freshness {
    if !state.is_live() {
        Freshness::Stopped
    } else if now - updated > SILENT_AFTER_S {
        Freshness::Silent {
            seconds: now - updated,
        }
    } else {
        Freshness::Live
    }
}

/// Polling period: fast while live, slow otherwise (to notice a new run).
pub fn poll_interval_ms(f: Freshness) -> u32 {
    match f {
        Freshness::Live => 3_000,
        Freshness::Silent { .. } => 10_000,
        Freshness::Stopped => 30_000,
    }
}

/// Viewer links from one question to the arrangements of fittings that show it: `(alternative id or None for the
/// whole question, arrangement label, href)`. A fitting needs a `view` (the view it opens in) to be linked.
pub fn question_arrangement_links(
    fittings: &[newvolim_fitting::api::FittingSummary],
    question: &str,
) -> Vec<(Option<String>, String, String)> {
    let mut out = Vec::new();
    for fitting in fittings {
        let Some(base) = fitting.view.as_deref().and_then(view_href) else { continue };
        for link in fitting.questions.iter().filter(|q| q.question == question) {
            let label = |id: &str| {
                fitting.arrangements.iter().find(|a| a.id == id).map_or_else(|| id.to_owned(), |a| {
                    if a.label.is_empty() { a.id.clone() } else { a.label.clone() }
                })
            };
            let href = |arrangement: &str| {
                let extra = serde_urlencoded::to_string([("fitting", fitting.id.as_str()), ("arrangement", arrangement)])
                    .unwrap_or_default();
                format!("{base}{}{extra}", if base.contains('?') { "&" } else { "?" })
            };
            if let Some(arrangement) = &link.arrangement {
                out.push((None, label(arrangement), href(arrangement)));
            }
            for alternative in &link.alternatives {
                out.push((Some(alternative.alternative.clone()), label(&alternative.arrangement), href(&alternative.arrangement)));
            }
        }
    }
    out
}

/// Link for a question's prepared view: a shared-view token (`sv_...`), a query (`?sharedView=...`),
/// a path, or a full http(s) URL. Anything else (e.g. `javascript:`) is refused.
pub fn view_href(view: &str) -> Option<String> {
    let v = view.trim();
    if v.is_empty() {
        None
    } else if v.starts_with("sv_")
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Some(format!("/?sharedView={v}"))
    } else if v.starts_with('?') {
        Some(format!("/{v}"))
    } else if (v.starts_with('/') && !v.starts_with("//"))
        || v.starts_with("https://")
        || v.starts_with("http://")
    {
        Some(v.to_owned())
    } else {
        None
    }
}

/// Split free-text arguments on whitespace, keeping double-quoted parts together.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_search_status::{ElementState, GraphEdge, GraphNode};

    fn node(id: &str, group: Option<&str>) -> GraphNode {
        GraphNode {
            id: id.into(),
            label: id.into(),
            group: group.map(Into::into),
            state: ElementState::Pending,
            confidence: None,
            attrs: Default::default(),
        }
    }

    fn edge(a: &str, b: &str, kind: &str) -> GraphEdge {
        GraphEdge {
            id: format!("{a}|{b}"),
            a: a.into(),
            b: b.into(),
            kind: kind.into(),
            state: ElementState::NoEvidence,
            confidence: None,
            label: String::new(),
            attrs: Default::default(),
        }
    }

    #[test]
    fn grouped_layout_uses_columns_and_skips_dangling_edges() {
        let g = EvidenceGraph {
            nodes: vec![
                node("1", Some("g1")),
                node("2a", Some("g2")),
                node("2b", Some("g2")),
                node("5", Some("g5")),
            ],
            edges: vec![
                edge("1", "2a", "link"),
                edge("2a", "2b", "contact"),
                edge("1", "5", "link"),
                edge("1", "missing", "link"),
            ],
        };
        let l = layout_graph(&g);
        assert_eq!(l.groups.len(), 3);
        assert_eq!(l.nodes[1].x, l.nodes[2].x);
        assert!(l.nodes[2].y > l.nodes[1].y);
        assert_eq!(l.edges.len(), 3);
        assert!(l.edges[0].path.contains(" L "));
        assert!(l.edges[1].path.contains(" Q "), "same column is an arc");
        assert!(l.edges[2].path.contains(" Q "), "long jumps bow");
        assert_eq!(l.kinds, vec!["link".to_owned(), "contact".to_owned()]);
        assert_eq!(dash_for_kind(&l.kinds, "link"), "");
        assert_eq!(dash_for_kind(&l.kinds, "contact"), "5 3");
        assert!(l.width > l.nodes[3].x && l.height > l.nodes[2].y);
    }

    #[test]
    fn ungrouped_layout_is_a_circle_and_fits_fifty_nodes() {
        let nodes: Vec<GraphNode> = (0..50).map(|i| node(&i.to_string(), None)).collect();
        let edges = (0..150)
            .map(|i| edge(&(i % 50).to_string(), &((i * 7 + 3) % 50).to_string(), "e"))
            .collect();
        let l = layout_graph(&EvidenceGraph { nodes, edges });
        assert_eq!(l.nodes.len(), 50);
        assert_eq!(l.edges.len(), 150);
        for n in &l.nodes {
            assert!(n.x >= NODE_RADIUS && n.x <= l.width - NODE_RADIUS);
            assert!(n.y >= NODE_RADIUS && n.y <= l.height - NODE_RADIUS);
        }
        // neighbours are far enough apart to read labels
        let d =
            ((l.nodes[0].x - l.nodes[1].x).powi(2) + (l.nodes[0].y - l.nodes[1].y).powi(2)).sqrt();
        assert!(d > 2.0 * NODE_RADIUS + 6.0, "{d}");
    }

    #[test]
    fn sparkline_scales_into_the_box() {
        let (s, lo, hi) = sparkline(&[(0.0, 5.0), (10.0, 0.0), (20.0, 10.0)], 100.0, 20.0);
        assert_eq!(s, "0.0,10.0 50.0,20.0 100.0,0.0");
        assert_eq!((lo, hi), (0.0, 10.0));
        assert_eq!(sparkline(&[(3.0, 2.0)], 10.0, 4.0).0, "0,0.0 10.0,0.0");
        assert_eq!(sparkline(&[], 1.0, 1.0).0, "");
    }

    #[test]
    fn freshness_tells_live_from_silent_from_stopped() {
        assert_eq!(freshness(RunState::Running, 100.0, 110.0), Freshness::Live);
        assert!(matches!(
            freshness(RunState::IdleWaitingForInput, 100.0, 1000.0),
            Freshness::Silent { .. }
        ));
        assert_eq!(
            freshness(RunState::Parked, 100.0, 110.0),
            Freshness::Stopped
        );
        assert!(poll_interval_ms(Freshness::Live) < poll_interval_ms(Freshness::Stopped));
    }

    #[test]
    fn view_links_accept_tokens_queries_paths_and_http_only() {
        assert_eq!(
            view_href("sv_9d6d").as_deref(),
            Some("/?sharedView=sv_9d6d")
        );
        assert_eq!(
            view_href("?sharedView=sv_1").as_deref(),
            Some("/?sharedView=sv_1")
        );
        assert_eq!(view_href("/?dataset=a").as_deref(), Some("/?dataset=a"));
        assert_eq!(
            view_href("http://host:9876/?sharedView=x").as_deref(),
            Some("http://host:9876/?sharedView=x")
        );
        assert_eq!(view_href("javascript:alert(1)"), None);
        assert_eq!(view_href("//evil.example/"), None);
        assert_eq!(view_href(" "), None);
    }

    #[test]
    fn formatting() {
        assert_eq!(format_number(3.0), "3");
        assert_eq!(format_number(0.31234), "0.312");
        assert_eq!(format_duration(387.0), "6 min 27 s");
        assert_eq!(format_age(2.0), "just now");
        assert_eq!(format_age(7200.0), "2 h ago");
        assert_eq!(
            split_args(r#"--budget 60 --note "two words" {catalog}"#),
            vec!["--budget", "60", "--note", "two words", "{catalog}"]
        );
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn question_links_point_at_fitting_arrangements() {
        let fittings: Vec<newvolim_fitting::api::FittingSummary> = serde_json::from_value(serde_json::json!([{
            "id": "fit-1", "title": "", "revision": 3, "updatedAtMs": 0, "datasets": [], "members": 2,
            "arrangements": [{"id": "q7-a", "label": "Q7 A"}, {"id": "q7-b", "label": ""}],
            "linkSets": [], "view": "sv_abc",
            "questions": [{"question": "Q7", "arrangement": "q7-a", "alternatives": [{"alternative": "B", "arrangement": "q7-b"}]}]
        }, {
            "id": "no-view", "title": "", "revision": 1, "updatedAtMs": 0, "datasets": [], "members": 0,
            "arrangements": [], "linkSets": [],
            "questions": [{"question": "Q7", "alternatives": [{"alternative": "A", "arrangement": "x"}]}]
        }]))
        .unwrap();
        let links = question_arrangement_links(&fittings, "Q7");
        assert_eq!(links.len(), 2, "a fitting without a view is not linked");
        assert_eq!(links[0], (None, "Q7 A".to_owned(), "/?sharedView=sv_abc&fitting=fit-1&arrangement=q7-a".to_owned()));
        assert_eq!(links[1].0.as_deref(), Some("B"));
        assert_eq!(links[1].1, "q7-b");
        assert!(question_arrangement_links(&fittings, "Q8").is_empty());
        // Real ids carry ':' and '.': the value is query-encoded and decodes back exactly.
        let mut real = fittings[0].clone();
        real.questions[0].alternatives[0].arrangement = "q.siblings:disk13.alt2".into();
        let links = question_arrangement_links(&[real], "Q7");
        assert_eq!(links[1].2, "/?sharedView=sv_abc&fitting=fit-1&arrangement=q.siblings%3Adisk13.alt2");
        let query = links[1].2.split_once('?').unwrap().1;
        let values: Vec<(String, String)> = serde_urlencoded::from_str(query).unwrap();
        assert_eq!(values[2], ("arrangement".to_owned(), "q.siblings:disk13.alt2".to_owned()));
    }
}
