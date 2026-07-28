//! The explorer window: filter panel, graph canvas, detail pane.

use eframe::egui;
use egui::{Color32, Pos2, Rect, Sense, Stroke, Vec2 as EVec2};
use fbgraph_core::{EdgeKind, NodeKind};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::graph::{fts_query, Graph, MediaOwner};
use crate::layout::{self, LayoutInput, LayoutState, Vec2};
use crate::media::{Lightbox, Outcome};
use crate::transcript::{self, Transcript};

pub struct App {
    graph: Graph,
    media_root: PathBuf,

    // ---- filters
    node_kinds: HashSet<NodeKind>,
    edge_kinds: HashSet<EdgeKind>,
    min_weight: f32,
    hide_self: bool,
    hide_bots: bool,
    /// Exclude threads Facebook filed as spam, and everyone who only appears in them.
    hide_filtered_threads: bool,
    /// Drop people with fewer than this many visible connections.
    min_degree: u32,
    /// Inclusive year range; an edge shows if its active span overlaps it.
    year_from: i32,
    year_to: i32,
    year_bounds: (i32, i32),

    // ---- view
    /// Local index -> graph node id for the currently visible subset.
    visible: Vec<u32>,
    /// Graph node id -> local index, or `u32::MAX`.
    local_of: Vec<u32>,
    /// Edges over local indices.
    local_edges: Vec<(u32, u32, f32)>,
    layout: Arc<LayoutState>,
    last_layout_version: u64,
    dirty: bool,

    pan: EVec2,
    zoom: f32,
    selected: Option<u32>,
    hovered: Option<u32>,
    dragging: Option<usize>,

    // ---- search
    search: String,
    search_hits: Vec<SearchHit>,
    search_error: Option<String>,

    detail: Option<Detail>,
    tab: Tab,
    transcript: Option<Transcript>,
    lightbox: Option<Lightbox>,
    /// Image URIs to release at the top of the next frame. Freeing a texture mid-frame
    /// destroys it before wgpu submits the draw commands that reference it, which is a
    /// validation error and a hard crash.
    forget_queue: Vec<String>,
}

struct SearchHit {
    node: u32,
    label: String,
    sub: String,
    /// Set for message hits: clicking opens the thread's transcript at this moment
    /// rather than merely selecting the node.
    anchor_ts: Option<i64>,
}

/// Cached detail-pane content, recomputed only when the selection changes.
struct Detail {
    node: u32,
    lines: Vec<(String, String)>,
    neighbours: Vec<(u32, String, String)>,
    /// Activity rows. `link` makes the row clickable: a thread to open, or a person to
    /// select — this is what connects people back to their conversations.
    activity: Vec<(Link, String, String)>,
    /// Export-relative media paths. Kept relative so every consumer builds its cache
    /// key through `media::uri_for` and they can never disagree.
    media: Vec<String>,
    /// (images+gifs, videos) available to browse for this node.
    media_counts: (i64, i64),
}

/// What clicking an activity row does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    /// Open this thread's transcript.
    Thread(u32),
    /// Select this person.
    Person(u32),
}

/// Which pane the right-hand side is showing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Details,
    Transcript,
}

/// Something a click in the right panel asked for, applied after rendering so the draw
/// pass can borrow the panel's state immutably.
enum Action {
    Tab(Tab),
    Select(u32),
    OpenThread(u32),
    Lightbox(MediaOwner, Option<String>),
    LoadOlder,
    LoadNewer,
    ToggleSystem,
    /// The focused message has been brought into view; stop re-scrolling to it.
    ScrolledToFocus,
}

fn kind_color(k: NodeKind) -> Color32 {
    match k {
        NodeKind::Person => Color32::from_rgb(0x6c, 0xa8, 0xf0),
        NodeKind::Thread => Color32::from_rgb(0x62, 0xc7, 0x9a),
        NodeKind::Group => Color32::from_rgb(0xe0, 0xa0, 0x54),
        NodeKind::Event => Color32::from_rgb(0xd1, 0x75, 0xc4),
        NodeKind::Page => Color32::from_rgb(0xc9, 0x6b, 0x6b),
        NodeKind::Place => Color32::from_rgb(0x5c, 0xbe, 0xc4),
        NodeKind::App => Color32::from_rgb(0x99, 0x9a, 0xa5),
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, graph: Graph, media_root: PathBuf) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        cc.egui_ctx.style_mut(|s| {
            s.visuals.panel_fill = Color32::from_rgb(0x14, 0x16, 0x1a);
        });

        let n = graph.nodes.len();

        // Timeline bounds come from the edges themselves; some records carry timestamp 0
        // or absurd future dates, so clamp to a sane window.
        let years: Vec<i32> = graph
            .edges
            .iter()
            .flat_map(|e| [e.first_ts, e.last_ts])
            .flatten()
            .filter(|t| *t > 0)
            .map(year_of)
            .filter(|y| (1990..=2100).contains(y))
            .collect();
        let lo = years.iter().copied().min().unwrap_or(2004);
        let hi = years.iter().copied().max().unwrap_or(2026);

        let mut app = App {
            graph,
            media_root,
            node_kinds: NodeKind::ALL.into_iter().collect(),
            // Co-participation alone gives the clearest first view; the structural
            // edges to threads/groups are opt-in because they dominate the picture.
            edge_kinds: [
                EdgeKind::CoParticipant,
                EdgeKind::FriendOf,
                EdgeKind::FamilyMember,
                EdgeKind::CommentedOn,
                EdgeKind::ReactedTo,
            ]
            .into_iter()
            .collect(),
            min_weight: 0.0,
            // The account owner is in every conversation, so drawing them turns the
            // graph into a star centred on one node and buries the community structure.
            // Hidden by default; the checkbox brings them back.
            hide_self: true,
            hide_bots: true,
            hide_filtered_threads: true,
            min_degree: 1,
            year_from: lo,
            year_to: hi,
            year_bounds: (lo, hi),
            visible: Vec::new(),
            local_of: vec![u32::MAX; n],
            local_edges: Vec::new(),
            layout: Arc::new(LayoutState::default()),
            last_layout_version: 0,
            dirty: true,
            pan: EVec2::ZERO,
            zoom: 1.0,
            selected: None,
            hovered: None,
            dragging: None,
            search: String::new(),
            search_hits: Vec::new(),
            search_error: None,
            detail: None,
            tab: Tab::Details,
            transcript: None,
            lightbox: None,
            forget_queue: Vec::new(),
        };
        app.node_kinds.remove(&NodeKind::App);
        app
    }

    /// Decide which nodes and edges are visible, then kick off a fresh layout.
    fn rebuild(&mut self, ctx: &egui::Context) {
        let g = &self.graph;

        // A thread is spam if Facebook filed it under filtered_threads/message_requests.
        let spam_thread = |id: u32| -> bool {
            matches!(
                g.nodes[id as usize].category.as_deref(),
                Some("filtered_threads") | Some("message_requests")
            )
        };

        let node_ok = |id: u32| -> bool {
            let n = &g.nodes[id as usize];
            if !self.node_kinds.contains(&n.kind) {
                return false;
            }
            if self.hide_self && n.is_self {
                return false;
            }
            if self.hide_bots && n.is_bot {
                return false;
            }
            if self.hide_filtered_threads && n.kind == NodeKind::Thread && spam_thread(id) {
                return false;
            }
            true
        };

        // People who appear *only* in spam threads are spam accounts; drop them too,
        // otherwise 16k strangers swamp the ~1k real contacts.
        let mut only_spam = vec![false; g.nodes.len()];
        if self.hide_filtered_threads {
            for (i, n) in g.nodes.iter().enumerate() {
                if n.kind != NodeKind::Person || n.is_self {
                    continue;
                }
                let mut any = false;
                let mut real = false;
                for &ei in &g.incident[i] {
                    let e = &g.edges[ei as usize];
                    let other = if e.src == i as u32 { e.dst } else { e.src };
                    if g.nodes[other as usize].kind == NodeKind::Thread {
                        any = true;
                        if !spam_thread(other) {
                            real = true;
                            break;
                        }
                    } else {
                        real = true;
                        break;
                    }
                }
                only_spam[i] = any && !real;
            }
        }

        let mut keep: Vec<bool> =
            (0..g.nodes.len() as u32).map(|id| node_ok(id) && !only_spam[id as usize]).collect();

        // An edge survives the timeline filter if its active span overlaps the selected
        // years. Undated edges (friend lists carry no usable timestamp for some records)
        // always show, rather than vanishing whenever the slider is touched.
        let whole_range =
            self.year_from <= self.year_bounds.0 && self.year_to >= self.year_bounds.1;
        let in_years = |e: &crate::graph::Edge| -> bool {
            if whole_range {
                return true;
            }
            let span = [e.first_ts, e.last_ts];
            let dated: Vec<i32> =
                span.into_iter().flatten().filter(|t| *t > 0).map(year_of).collect();
            match (dated.iter().min(), dated.iter().max()) {
                (Some(&a), Some(&b)) => a <= self.year_to && b >= self.year_from,
                _ => true,
            }
        };

        let edge_ok = |e: &crate::graph::Edge, keep: &[bool]| -> bool {
            self.edge_kinds.contains(&e.kind)
                && e.weight >= self.min_weight
                && in_years(e)
                && keep[e.src as usize]
                && keep[e.dst as usize]
        };

        // Degree filter, applied against the edges that survived the kind filter.
        if self.min_degree > 0 {
            let mut deg = vec![0u32; g.nodes.len()];
            for e in &g.edges {
                if edge_ok(e, &keep) {
                    deg[e.src as usize] += 1;
                    deg[e.dst as usize] += 1;
                }
            }
            for (i, k) in keep.iter_mut().enumerate() {
                if *k && deg[i] < self.min_degree {
                    *k = false;
                }
            }
        }

        self.visible = (0..g.nodes.len() as u32).filter(|&i| keep[i as usize]).collect();
        self.local_of.iter_mut().for_each(|v| *v = u32::MAX);
        for (local, &id) in self.visible.iter().enumerate() {
            self.local_of[id as usize] = local as u32;
        }

        self.local_edges = g
            .edges
            .iter()
            .filter(|e| edge_ok(e, &keep))
            .map(|e| (self.local_of[e.src as usize], self.local_of[e.dst as usize], e.weight))
            .filter(|(a, b, _)| *a != u32::MAX && *b != u32::MAX)
            .collect();

        // Repulsion mass grows with degree so hubs get room, but sub-linearly or a
        // 600-edge hub would fling everything off screen.
        let mut mass = vec![1.0f32; self.visible.len()];
        for &(a, b, _) in &self.local_edges {
            mass[a as usize] += 0.15;
            mass[b as usize] += 0.15;
        }

        // Cancel any in-flight layout and wait for the worker to notice before starting
        // a new one, so two workers never write to the same positions vector.
        self.layout.cancel.store(true, Ordering::Relaxed);
        while self.layout.running.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }

        let state = Arc::new(LayoutState::default());
        self.layout = state.clone();
        self.last_layout_version = 0;
        state.running.store(true, Ordering::Relaxed);

        let input =
            LayoutInput { count: self.visible.len(), edges: self.local_edges.clone(), mass };
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            layout::run(input, state, 600, move || ctx2.request_repaint());
        });

        self.dirty = false;
    }

    fn world_to_screen(&self, p: Vec2, centre: Pos2) -> Pos2 {
        Pos2::new(
            centre.x + (p.x * self.zoom) + self.pan.x,
            centre.y + (p.y * self.zoom) + self.pan.y,
        )
    }

    fn screen_to_world(&self, p: Pos2, centre: Pos2) -> Vec2 {
        Vec2 {
            x: (p.x - centre.x - self.pan.x) / self.zoom,
            y: (p.y - centre.y - self.pan.y) / self.zoom,
        }
    }

    /// Select the best node whose label contains `name`, preferring an exact match and
    /// then the most-connected candidate. Returns false if nothing matched.
    pub fn select_by_name(&mut self, name: &str) -> bool {
        let needle = name.to_lowercase();
        let mut best: Option<(bool, f32, u32)> = None;
        for n in &self.graph.nodes {
            let label = n.label.to_lowercase();
            if !label.contains(&needle) {
                continue;
            }
            let cand = (label == needle, n.degree, n.id);
            if best.is_none_or(|b| (cand.0, cand.1) > (b.0, b.1)) {
                best = Some(cand);
            }
        }
        if let Some((_, _, id)) = best {
            self.select(id);
            return true;
        }
        false
    }

    fn select(&mut self, id: u32) {
        self.selected = Some(id);
        self.detail = Some(self.build_detail(id));
    }

    fn build_detail(&self, id: u32) -> Detail {
        let g = &self.graph;
        let n = g.node(id);
        let mut lines = Vec::new();
        let mut neighbours = Vec::new();
        let mut activity: Vec<(Link, String, String)> = Vec::new();
        let mut media = Vec::new();
        let mut media_counts = (0, 0);

        lines.push(("Kind".into(), n.kind.as_str().into()));
        if let (Some(a), Some(b)) = (n.first_seen, n.last_seen) {
            lines.push(("Active".into(), format!("{} – {}", ymd(a), ymd(b))));
        }

        match n.kind {
            NodeKind::Person => {
                if let Ok(s) = g.person_stats(id) {
                    lines.push(("Messages sent".into(), group_digits(s.chat)));
                    if s.system > 0 {
                        // Shown so the chat-only count is explainable rather than
                        // mysteriously lower than the raw row count.
                        lines.push((
                            "System events".into(),
                            format!("{} (not counted)", group_digits(s.system)),
                        ));
                    }
                    if let (Some(f), Some(l)) = (s.first, s.last) {
                        lines.push((
                            "Messaging".into(),
                            format!("{} – {}", ymd(f / 1000), ymd(l / 1000)),
                        ));
                    }
                }
                if let Ok(aliases) = g.aliases(id) {
                    if aliases.len() > 1 {
                        lines.push(("Also seen as".into(), aliases.join(", ")));
                    }
                }
                for (other, w) in g.top_correspondents(id, 12) {
                    neighbours.push((other, g.node(other).label.clone(), format!("{w:.1}")));
                }
                if let Ok(threads) = g.person_threads(id, 12) {
                    for (tid, label, count) in threads {
                        activity.push((
                            Link::Thread(tid),
                            label,
                            format!("{} messages", group_digits(count)),
                        ));
                    }
                }
                media_counts = g.media_counts(MediaOwner::Person(id)).unwrap_or((0, 0));
                if let Ok(items) = g.media_list(MediaOwner::Person(id), 5000) {
                    media = items
                        .iter()
                        .rev()
                        .filter(|i| i.kind != "video")
                        .take(9)
                        .map(|i| i.path.clone())
                        .collect();
                }
            }
            NodeKind::Thread => {
                if let Some(cat) = &n.category {
                    lines.push(("Folder".into(), cat.clone()));
                }
                if let Ok(total) = g.thread_total(id) {
                    lines.push(("Messages".into(), group_digits(total)));
                }
                if let Ok(rows) = g.thread_breakdown(id, 20) {
                    for (pid, label, count) in rows {
                        activity.push((
                            Link::Person(pid),
                            label,
                            format!("{} messages", group_digits(count)),
                        ));
                    }
                }
                media_counts = g.media_counts(MediaOwner::Thread(id)).unwrap_or((0, 0));
                if let Ok(items) = g.media_list(MediaOwner::Thread(id), 5000) {
                    media = items
                        .iter()
                        .rev()
                        .filter(|i| i.kind != "video")
                        .take(9)
                        .map(|i| i.path.clone())
                        .collect();
                }
            }
            _ => {
                for &ei in &g.incident[id as usize] {
                    let e = &g.edges[ei as usize];
                    let other = if e.src == id { e.dst } else { e.src };
                    neighbours.push((
                        other,
                        g.node(other).label.clone(),
                        e.kind.as_str().to_string(),
                    ));
                    if neighbours.len() >= 30 {
                        break;
                    }
                }
            }
        }

        Detail { node: id, lines, neighbours, activity, media, media_counts }
    }

    /// Deep-link into the selected node's conversation. For a thread that is its own
    /// transcript; for a person it is their busiest one.
    pub fn open_selected_transcript(&mut self) {
        let Some(id) = self.selected else { return };
        let thread = match self.graph.node(id).kind {
            NodeKind::Thread => Some(id),
            _ => self.graph.person_threads(id, 1).ok().and_then(|t| t.first().map(|x| x.0)),
        };
        if let Some(t) = thread {
            self.open_transcript(t, None, None);
        }
    }

    /// Deep-link into the selected node's media browser, optionally landing on its most
    /// recent video rather than its most recent item.
    pub fn open_selected_media(&mut self, prefer_video: bool) {
        let Some(id) = self.selected else { return };
        let owner = self.media_owner(id);
        let start =
            prefer_video.then(|| self.graph.media_list(owner, 20_000).ok()).flatten().and_then(
                |items| items.iter().rev().find(|i| i.kind == "video").map(|i| i.path.clone()),
            );
        self.open_lightbox(owner, start.as_deref());
    }

    /// Open a thread's transcript, optionally scrolled to a particular message.
    fn open_transcript(&mut self, thread: u32, anchor_ts: Option<i64>, focus: Option<i64>) {
        self.transcript = Some(Transcript::open(&self.graph, thread, anchor_ts, focus));
        self.tab = Tab::Transcript;
        self.select(thread);
    }

    fn open_lightbox(&mut self, owner: MediaOwner, start: Option<&str>) {
        self.lightbox = Lightbox::open(&self.graph, owner, start, &self.media_root);
    }

    /// The media owner for the current selection, if it has any.
    fn media_owner(&self, id: u32) -> MediaOwner {
        match self.graph.node(id).kind {
            NodeKind::Thread => MediaOwner::Thread(id),
            _ => MediaOwner::Person(id),
        }
    }

    fn run_search(&mut self) {
        self.search_hits.clear();
        self.search_error = None;
        let q = self.search.trim();
        if q.len() < 2 {
            return;
        }
        let lower = q.to_lowercase();

        // Node labels first — usually what someone typing a name wants.
        for n in &self.graph.nodes {
            if n.label.to_lowercase().contains(&lower) {
                self.search_hits.push(SearchHit {
                    node: n.id,
                    label: n.label.clone(),
                    sub: n.kind.as_str().to_string(),
                    anchor_ts: None,
                });
                if self.search_hits.len() >= 20 {
                    break;
                }
            }
        }

        if let Some(fts) = fts_query(q) {
            match self.graph.search_messages(&fts, 20) {
                Ok(rows) => {
                    for hit in rows {
                        self.search_hits.push(SearchHit {
                            node: hit.thread_id,
                            label: format!("{} — {}", hit.thread, hit.sender),
                            sub: format!(
                                "{} · {}",
                                ymd(hit.ts_ms / 1000),
                                truncate(&hit.snippet, 70)
                            ),
                            anchor_ts: Some(hit.ts_ms),
                        });
                    }
                }
                Err(e) => self.search_error = Some(e.to_string()),
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Release textures retired last frame. This must happen before anything paints:
        // the previous frame has been submitted, so wgpu keeps its resources alive until
        // that work completes, whereas freeing mid-frame destroys a texture the pending
        // command buffer still references.
        for uri in std::mem::take(&mut self.forget_queue) {
            ctx.forget_image(&uri);
        }

        if self.dirty {
            self.rebuild(ctx);
        }

        self.left_panel(ctx);
        self.right_panel(ctx);
        self.canvas(ctx);

        // Drawn last so it sits above the graph and swallows input meant for it.
        if let Some(lb) = &mut self.lightbox {
            match lb.show(ctx, &mut self.forget_queue) {
                Outcome::Stay => {}
                Outcome::Close => self.lightbox = None,
                // Backlink from a photo to where it was sent: close the viewer and open
                // the conversation on that message.
                Outcome::JumpToMessage { thread, message_id, ts } => {
                    self.lightbox = None;
                    self.open_transcript(thread, Some(ts), Some(message_id));
                }
            }
        }
    }
}

impl App {
    fn left_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("filters").default_width(230.0).show(ctx, |ui| {
            ui.add_space(6.0);
            ui.heading("Facebook graph");
            ui.label(
                egui::RichText::new(format!(
                    "{} of {} nodes · {} edges",
                    group_digits(self.visible.len() as i64),
                    group_digits(self.graph.nodes.len() as i64),
                    group_digits(self.local_edges.len() as i64)
                ))
                .small()
                .weak(),
            );
            ui.separator();

            ui.label(egui::RichText::new("Search").strong());
            if ui.text_edit_singleline(&mut self.search).changed() {
                self.run_search();
            }
            if let Some(err) = &self.search_error {
                ui.colored_label(Color32::LIGHT_RED, truncate(err, 60));
            }
            if !self.search_hits.is_empty() {
                egui::ScrollArea::vertical().max_height(180.0).id_salt("hits").show(ui, |ui| {
                    let hits: Vec<(u32, String, String, Option<i64>)> = self
                        .search_hits
                        .iter()
                        .map(|h| (h.node, h.label.clone(), h.sub.clone(), h.anchor_ts))
                        .collect();
                    for (node, label, sub, anchor) in hits {
                        if ui.selectable_label(false, format!("{label}\n{sub}")).clicked() {
                            match anchor {
                                // A message hit: open the conversation at that moment.
                                Some(ts) => self.open_transcript(node, Some(ts), None),
                                None => self.select(node),
                            }
                            // Centre the view on the hit if it is currently drawn.
                            let local = self.local_of[node as usize];
                            if local != u32::MAX {
                                if let Some(p) =
                                    self.layout.positions.lock().unwrap().get(local as usize)
                                {
                                    self.pan = EVec2::new(-p.x * self.zoom, -p.y * self.zoom);
                                }
                            }
                        }
                    }
                });
            }

            ui.separator();
            let mut changed = false;

            egui::CollapsingHeader::new("Node types").default_open(true).show(ui, |ui| {
                for k in NodeKind::ALL {
                    let mut on = self.node_kinds.contains(&k);
                    let count = self.graph.nodes.iter().filter(|n| n.kind == k).count();
                    if ui
                        .checkbox(
                            &mut on,
                            format!("{} ({})", k.as_str(), group_digits(count as i64)),
                        )
                        .changed()
                    {
                        if on {
                            self.node_kinds.insert(k);
                        } else {
                            self.node_kinds.remove(&k);
                        }
                        changed = true;
                    }
                }
            });

            egui::CollapsingHeader::new("Connections").default_open(true).show(ui, |ui| {
                for k in EdgeKind::ALL {
                    let count = self.graph.edges.iter().filter(|e| e.kind == k).count();
                    if count == 0 {
                        continue;
                    }
                    let mut on = self.edge_kinds.contains(&k);
                    if ui
                        .checkbox(
                            &mut on,
                            format!("{} ({})", k.as_str(), group_digits(count as i64)),
                        )
                        .changed()
                    {
                        if on {
                            self.edge_kinds.insert(k);
                        } else {
                            self.edge_kinds.remove(&k);
                        }
                        changed = true;
                    }
                }
            });

            ui.separator();
            changed |= ui
                .checkbox(&mut self.hide_filtered_threads, "Hide spam threads & senders")
                .changed();
            changed |= ui.checkbox(&mut self.hide_bots, "Hide bots (Meta AI, …)").changed();
            changed |= ui.checkbox(&mut self.hide_self, "Hide me").changed();
            changed |= ui
                .add(egui::Slider::new(&mut self.min_degree, 0..=20).text("min connections"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut self.min_weight, 0.0..=20.0).text("min strength"))
                .changed();

            ui.add_space(4.0);
            ui.label(egui::RichText::new("Years").strong());
            let (lo, hi) = self.year_bounds;
            changed |=
                ui.add(egui::Slider::new(&mut self.year_from, lo..=hi).text("from")).changed();
            changed |= ui.add(egui::Slider::new(&mut self.year_to, lo..=hi).text("to")).changed();
            // Keep the handles from crossing over into an empty range.
            if self.year_from > self.year_to {
                self.year_to = self.year_from;
            }

            if changed {
                self.dirty = true;
            }

            ui.separator();
            if ui.button("Reset view").clicked() {
                self.pan = EVec2::ZERO;
                self.zoom = 1.0;
            }
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("drag to pan · scroll to zoom · drag a node to move it")
                    .small()
                    .weak(),
            );
        });
    }

    fn right_panel(&mut self, ctx: &egui::Context) {
        let Some(detail) = &self.detail else { return };
        let node = self.graph.node(detail.node);
        let title = node.label.clone();
        let colour = kind_color(node.kind);
        // The transcript needs room to read; details do not.
        let width = if self.tab == Tab::Transcript { 540.0 } else { 340.0 };

        // Actions are collected during the pass and applied after, because rendering
        // borrows `self.detail` / `self.transcript` immutably.
        let mut action: Option<Action> = None;

        egui::SidePanel::right("detail")
            .default_width(width)
            .min_width(300.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(EVec2::splat(12.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 5.0, colour);
                    ui.heading(truncate(&title, 40));
                });

                if self.transcript.is_some() {
                    ui.horizontal(|ui| {
                        if ui.selectable_label(self.tab == Tab::Details, "Details").clicked() {
                            action = Some(Action::Tab(Tab::Details));
                        }
                        if ui.selectable_label(self.tab == Tab::Transcript, "Transcript").clicked()
                        {
                            action = Some(Action::Tab(Tab::Transcript));
                        }
                    });
                }
                ui.separator();

                match self.tab {
                    Tab::Details => self.details_tab(ui, &mut action),
                    Tab::Transcript => self.transcript_tab(ui, &mut action),
                }
            });

        match action {
            Some(Action::Tab(t)) => self.tab = t,
            Some(Action::Select(id)) => {
                self.select(id);
                self.tab = Tab::Details;
            }
            Some(Action::OpenThread(id)) => self.open_transcript(id, None, None),
            Some(Action::Lightbox(owner, path)) => self.open_lightbox(owner, path.as_deref()),
            Some(Action::LoadOlder) => {
                if let Some(t) = &mut self.transcript {
                    t.load_older(&self.graph);
                }
            }
            Some(Action::LoadNewer) => {
                if let Some(t) = &mut self.transcript {
                    t.load_newer(&self.graph);
                }
            }
            Some(Action::ToggleSystem) => {
                if let Some(t) = &mut self.transcript {
                    t.show_system = !t.show_system;
                }
            }
            Some(Action::ScrolledToFocus) => {
                if let Some(t) = &mut self.transcript {
                    t.scroll_pending = false;
                }
            }
            None => {}
        }
    }

    fn details_tab(&self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let Some(detail) = &self.detail else { return };
        egui::ScrollArea::vertical().id_salt("detail").show(ui, |ui| {
            egui::Grid::new("facts").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                for (k, v) in &detail.lines {
                    ui.label(egui::RichText::new(k).weak().small());
                    ui.label(v);
                    ui.end_row();
                }
            });

            let is_thread = self.graph.node(detail.node).kind == NodeKind::Thread;
            if is_thread {
                ui.add_space(6.0);
                if ui.button("Read conversation ▸").clicked() {
                    *action = Some(Action::OpenThread(detail.node));
                }
            }

            if !detail.neighbours.is_empty() {
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Connections").strong());
                for (id, label, note) in &detail.neighbours {
                    if ui.selectable_label(false, format!("{label}  ·  {note}")).clicked() {
                        *action = Some(Action::Select(*id));
                    }
                }
            }

            if !detail.activity.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(if is_thread { "Participants" } else { "Conversations" })
                        .strong(),
                );
                for (link, label, note) in &detail.activity {
                    let row =
                        ui.selectable_label(false, format!("{}  ·  {note}", truncate(label, 30)));
                    match link {
                        Link::Thread(t) => {
                            if row.on_hover_text("open this conversation").clicked() {
                                *action = Some(Action::OpenThread(*t));
                            }
                        }
                        Link::Person(p) => {
                            if row.clicked() {
                                *action = Some(Action::Select(*p));
                            }
                        }
                    }
                }
            }

            let (pics, vids) = detail.media_counts;
            if pics + vids > 0 {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Media").strong());
                    ui.label(
                        egui::RichText::new(format!(
                            "{} photos · {} videos",
                            group_digits(pics),
                            group_digits(vids)
                        ))
                        .small()
                        .weak(),
                    );
                });
                if ui.button("Browse all ▸").clicked() {
                    *action = Some(Action::Lightbox(self.media_owner(detail.node), None));
                }
                ui.horizontal_wrapped(|ui| {
                    for rel in &detail.media {
                        // egui_extras decodes and caches these lazily off the UI thread.
                        let uri = crate::media::uri_for(&self.media_root, rel);
                        let img = ui.add(
                            egui::Image::new(uri)
                                .max_size(EVec2::splat(88.0))
                                .rounding(4.0)
                                .fit_to_original_size(1.0)
                                .sense(Sense::click()),
                        );
                        if img.on_hover_text("view full size").clicked() {
                            *action = Some(Action::Lightbox(
                                self.media_owner(detail.node),
                                Some(rel.clone()),
                            ));
                        }
                    }
                });
            }
        });
    }

    fn transcript_tab(&self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let Some(t) = &self.transcript else { return };

        ui.horizontal(|ui| {
            let mut show = t.show_system;
            if ui.checkbox(&mut show, "show events").changed() {
                *action = Some(Action::ToggleSystem);
            }
            ui.label(
                egui::RichText::new(format!("{} loaded", group_digits(t.rows.len() as i64)))
                    .small()
                    .weak(),
            );
        });
        ui.separator();

        let me_colour = Color32::from_rgb(0x8f, 0xd4, 0xa8);
        egui::ScrollArea::vertical().id_salt("transcript").show(ui, |ui| {
            if t.at_oldest {
                ui.label(egui::RichText::new("— start of conversation —").small().weak());
            } else if ui.button("load older").clicked() {
                *action = Some(Action::LoadOlder);
            }

            let mut last_day = String::new();
            // Consecutive messages from one person share a single name header — without
            // this, a back-and-forth reads as a wall of repeated names.
            let mut last_sender: Option<u32> = None;
            for row in t.visible() {
                let day = ymd(row.ts_ms / 1000);
                if day != last_day {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&day).small().weak());
                    last_day = day;
                    last_sender = None;
                }

                if !row.is_chat() {
                    last_sender = None;
                    // Messenger's own events, kept visible but clearly not speech, so a
                    // misclassification is obvious rather than silently swallowed.
                    ui.label(
                        egui::RichText::new(format!(
                            "· {} ·",
                            truncate(row.content.as_deref().unwrap_or(""), 90)
                        ))
                        .small()
                        .italics()
                        .color(Color32::from_gray(105)),
                    );
                    continue;
                }

                // The message a search hit or a photo backlink pointed at: ringed, and
                // scrolled into view once.
                let focused = t.focus == Some(row.id);
                let mark = ui.cursor().min;

                if last_sender != Some(row.sender_id) {
                    let is_self = self.graph.node(row.sender_id).is_self;
                    ui.horizontal(|ui| {
                        let name = egui::RichText::new(truncate(&row.sender, 24))
                            .small()
                            .strong()
                            .color(if is_self { me_colour } else { Color32::from_gray(165) });
                        // Clicking a name jumps to that person — the return leg of
                        // people-to-conversations navigation.
                        if ui.selectable_label(false, name).clicked() {
                            *action = Some(Action::Select(row.sender_id));
                        }
                    });
                    last_sender = Some(row.sender_id);
                }

                if let Some(body) = row.content.as_deref().filter(|c| !c.is_empty()) {
                    ui.label(body);
                }

                if !row.media.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for (path, kind) in &row.media {
                            if kind == "video" {
                                if ui.button("▶ video").clicked() {
                                    *action = Some(Action::Lightbox(
                                        MediaOwner::Thread(t.thread),
                                        Some(path.clone()),
                                    ));
                                }
                                continue;
                            }
                            let img = ui.add(
                                egui::Image::new(crate::media::uri_for(&self.media_root, path))
                                    .max_size(EVec2::splat(150.0))
                                    .rounding(4.0)
                                    .fit_to_original_size(1.0)
                                    .sense(Sense::click()),
                            );
                            if img.clicked() {
                                *action = Some(Action::Lightbox(
                                    MediaOwner::Thread(t.thread),
                                    Some(path.clone()),
                                ));
                            }
                        }
                    });
                }

                // Reactions belong to the message above, not to the conversation flow.
                let summary = transcript::summarise_reactions(row);
                if !summary.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for (emoji, count, who) in summary {
                            let text =
                                if count > 1 { format!("{emoji} {count}") } else { emoji.clone() };
                            ui.label(egui::RichText::new(text).small()).on_hover_text(who);
                        }
                    });
                }
                if focused {
                    let band = Rect::from_min_max(
                        egui::pos2(ui.min_rect().left(), mark.y - 3.0),
                        egui::pos2(ui.min_rect().right(), ui.cursor().min.y),
                    );
                    ui.painter().rect_stroke(
                        band,
                        3.0,
                        Stroke::new(1.0_f32, Color32::from_rgb(0xf0, 0xc8, 0x70)),
                    );
                    if t.scroll_pending {
                        ui.scroll_to_rect(band, Some(egui::Align::Center));
                        *action = Some(Action::ScrolledToFocus);
                    }
                }

                ui.add_space(5.0);
            }

            if t.at_newest {
                ui.label(egui::RichText::new("— end of conversation —").small().weak());
            } else if ui.button("load newer").clicked() {
                *action = Some(Action::LoadNewer);
            }
        });
    }

    fn canvas(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
            let rect = resp.rect;
            let centre = rect.center();
            painter.rect_filled(rect, 0.0, Color32::from_rgb(0x0e, 0x10, 0x14));

            let version = self.layout.version.load(Ordering::Relaxed);
            let positions = self.layout.positions.lock().unwrap().clone();
            self.last_layout_version = version;
            if positions.len() != self.visible.len() {
                painter.text(
                    centre,
                    egui::Align2::CENTER_CENTER,
                    "laying out…",
                    egui::FontId::proportional(14.0),
                    Color32::GRAY,
                );
                return;
            }

            // ---- input
            if resp.dragged() && self.dragging.is_none() {
                self.pan += resp.drag_delta();
            }
            if let Some(hover) = resp.hover_pos() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    // Zoom about the cursor so the point under it stays put.
                    let before = self.screen_to_world(hover, centre);
                    self.zoom = (self.zoom * (1.0 + scroll * 0.002)).clamp(0.05, 20.0);
                    let after = self.screen_to_world(hover, centre);
                    self.pan += EVec2::new(
                        (after.x - before.x) * self.zoom,
                        (after.y - before.y) * self.zoom,
                    );
                }
            }

            let radius_of = |id: u32, g: &Graph| -> f32 {
                let d = g.nodes[id as usize].degree;
                (3.0 + (1.0 + d).ln() * 1.6).min(18.0)
            };

            // ---- hit testing
            self.hovered = None;
            if let Some(hover) = resp.hover_pos() {
                let mut best = f32::MAX;
                for (local, &id) in self.visible.iter().enumerate() {
                    let sp = self.world_to_screen(positions[local], centre);
                    let r = (radius_of(id, &self.graph) * self.zoom).max(3.0) + 3.0;
                    let d = sp.distance(hover);
                    if d < r && d < best {
                        best = d;
                        self.hovered = Some(id);
                        if resp.drag_started() {
                            self.dragging = Some(local);
                        }
                    }
                }
            }
            if resp.drag_stopped() {
                self.dragging = None;
            }
            if let Some(local) = self.dragging {
                if let Some(p) = resp.interact_pointer_pos() {
                    let w = self.screen_to_world(p, centre);
                    if let Ok(mut lock) = self.layout.positions.lock() {
                        if local < lock.len() {
                            lock[local] = w;
                        }
                    }
                }
            }
            if resp.clicked() {
                if let Some(id) = self.hovered {
                    self.select(id);
                } else {
                    self.selected = None;
                    self.detail = None;
                }
            }

            // ---- highlight set: the selection and its immediate neighbours
            let mut highlight: HashSet<u32> = HashSet::new();
            if let Some(sel) = self.selected {
                highlight.insert(sel);
                for &ei in &self.graph.incident[sel as usize] {
                    let e = &self.graph.edges[ei as usize];
                    highlight.insert(if e.src == sel { e.dst } else { e.src });
                }
            }
            let dim = self.selected.is_some();

            // ---- edges, batched into a single mesh
            //
            // One Shape per edge would mean tens of thousands of draw commands per frame;
            // a single mesh keeps this at one.
            let mut mesh = egui::Mesh::default();
            for &(a, b, w) in &self.local_edges {
                let (pa, pb) = (positions[a as usize], positions[b as usize]);
                let (sa, sb) = (self.world_to_screen(pa, centre), self.world_to_screen(pb, centre));
                if !rect.intersects(Rect::from_two_pos(sa, sb)) {
                    continue;
                }
                let (ia, ib) = (self.visible[a as usize], self.visible[b as usize]);
                let lit = !dim || (highlight.contains(&ia) && highlight.contains(&ib));
                // Kept deliberately faint: with thousands of overlapping edges, anything
                // brighter accumulates into a white haze that hides the nodes.
                let alpha = if lit { (18.0 + w.min(20.0) * 2.6) as u8 } else { 6 };
                let colour = if lit && dim {
                    Color32::from_rgba_unmultiplied(0xff, 0xd2, 0x7a, 140)
                } else {
                    Color32::from_rgba_unmultiplied(0x8a, 0x9a, 0xc0, alpha)
                };
                add_line(
                    &mut mesh,
                    sa,
                    sb,
                    (0.6 + w.min(10.0) * 0.12) * self.zoom.min(2.0),
                    colour,
                );
            }
            painter.add(egui::Shape::mesh(mesh));

            // ---- nodes
            //
            // Labels are placed greedily in descending importance order, skipping any
            // that would collide with one already placed. Without this, dense clusters
            // render as a stack of unreadable overlapping names.
            let mut placed: Vec<Rect> = Vec::new();
            let mut order: Vec<usize> = (0..self.visible.len()).collect();
            order.sort_by(|&a, &b| {
                let (na, nb) = (
                    &self.graph.nodes[self.visible[a] as usize],
                    &self.graph.nodes[self.visible[b] as usize],
                );
                nb.degree.total_cmp(&na.degree)
            });

            for (local, &id) in self.visible.iter().enumerate() {
                let sp = self.world_to_screen(positions[local], centre);
                if !rect.expand(40.0).contains(sp) {
                    continue;
                }
                let n = &self.graph.nodes[id as usize];
                let r = (radius_of(id, &self.graph) * self.zoom.clamp(0.4, 2.5)).max(2.0);
                let lit = !dim || highlight.contains(&id);
                let mut c = kind_color(n.kind);
                if !lit {
                    c = c.gamma_multiply(0.25);
                }
                painter.circle_filled(sp, r, c);
                if Some(id) == self.selected {
                    painter.circle_stroke(sp, r + 3.0, Stroke::new(2.0_f32, Color32::WHITE));
                } else if Some(id) == self.hovered {
                    painter.circle_stroke(sp, r + 2.0, Stroke::new(1.5_f32, Color32::LIGHT_GRAY));
                }
            }

            // ---- labels, in a second pass so they always sit above every circle
            for local in order {
                let id = self.visible[local];
                let n = &self.graph.nodes[id as usize];
                let sp = self.world_to_screen(positions[local], centre);
                if !rect.contains(sp) {
                    continue;
                }
                let forced = Some(id) == self.hovered || Some(id) == self.selected;
                if !forced {
                    if dim && !highlight.contains(&id) {
                        continue;
                    }
                    // Below this, a name is noise rather than orientation.
                    if n.degree < 25.0 {
                        continue;
                    }
                }

                let text = truncate(&n.label, 28);
                let r = (radius_of(id, &self.graph) * self.zoom.clamp(0.4, 2.5)).max(2.0);
                let anchor = sp + EVec2::new(0.0, -r - 3.0);
                let galley = painter.layout_no_wrap(
                    text,
                    egui::FontId::proportional(11.0),
                    Color32::from_gray(225),
                );
                let box_ = Rect::from_min_size(
                    anchor - EVec2::new(galley.size().x * 0.5, galley.size().y),
                    galley.size(),
                );
                if !forced && placed.iter().any(|p| p.intersects(box_)) {
                    continue;
                }
                placed.push(box_.expand(1.0));

                // A dark plate keeps names legible over the edge haze.
                painter.rect_filled(
                    box_.expand2(EVec2::new(3.0, 1.0)),
                    2.0,
                    Color32::from_black_alpha(150),
                );
                painter.galley(box_.min, galley, Color32::from_gray(225));
            }

            if self.layout.running.load(Ordering::Relaxed) {
                painter.text(
                    rect.left_bottom() + EVec2::new(10.0, -10.0),
                    egui::Align2::LEFT_BOTTOM,
                    "laying out…",
                    egui::FontId::proportional(12.0),
                    Color32::from_gray(120),
                );
            }
        });
    }
}

/// Append a line to `mesh` as two triangles.
fn add_line(mesh: &mut egui::Mesh, a: Pos2, b: Pos2, width: f32, colour: Color32) {
    let d = b - a;
    let len = d.length();
    if len < 0.001 {
        return;
    }
    let n = EVec2::new(-d.y, d.x) / len * (width.max(0.4) * 0.5);
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(a + n, colour);
    mesh.colored_vertex(a - n, colour);
    mesh.colored_vertex(b - n, colour);
    mesh.colored_vertex(b + n, colour);
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n).collect::<String>() + "…"
}

/// Thousands separators, without pulling in a formatting crate.
fn group_digits(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn year_of(secs: i64) -> i32 {
    ymd(secs)[..4].parse().unwrap_or(1970)
}

/// Unix seconds as `YYYY-MM-DD`, via the civil-from-days algorithm — no chrono needed
/// for what is only ever a label.
pub fn ymd(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates() {
        assert_eq!(ymd(0), "1970-01-01");
        // 1287826446 is the timestamp on the earliest comment in this export.
        assert_eq!(ymd(1287826446), "2010-10-23");
        // Dates are UTC; this is the newest message in the export.
        assert_eq!(ymd(1784955490), "2026-07-25");
    }

    #[test]
    fn extracts_years() {
        assert_eq!(year_of(1287826446), 2010);
        assert_eq!(year_of(1784955490), 2026);
    }

    #[test]
    fn groups_digits() {
        assert_eq!(group_digits(658730), "658,730");
        assert_eq!(group_digits(7), "7");
        assert_eq!(group_digits(1000), "1,000");
    }

    #[test]
    fn truncates_on_chars_not_bytes() {
        // Slicing by byte would panic mid-codepoint on the emoji in thread titles.
        assert_eq!(truncate("🖕🖕🖕", 2), "🖕🖕…");
        assert_eq!(truncate("abc", 5), "abc");
    }
}
