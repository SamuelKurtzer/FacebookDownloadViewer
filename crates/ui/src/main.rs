//! Interactive explorer for the graph built by `fbgraph-ingest`.
//!
//!     fbgraph-ui --db graph.db --media ~/Downloads/FacebookDownload/export

mod app;
mod graph;
mod layout;
mod media;
mod transcript;
mod video;

use anyhow::{bail, Result};
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut db = PathBuf::from("graph.db");
    let mut media = PathBuf::from("export");
    let mut select = None;
    let mut open = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--db" => db = it.next().map(PathBuf::from).unwrap_or(db),
            "--media" => media = it.next().map(PathBuf::from).unwrap_or(media),
            "--select" => select = it.next(),
            "--open" => open = it.next(),
            "-h" | "--help" => {
                println!(
                    "usage: fbgraph-ui [--db graph.db] [--media <export dir>]\n\
                     \x20      [--select <name>] [--open transcript|media|video]\n\n\
                     --select picks a node by name; --open jumps straight into that\n\
                     node's conversation or media browser."
                );
                return Ok(());
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    if let Some(o) = &open {
        if !matches!(o.as_str(), "transcript" | "media" | "video") {
            bail!("--open expects 'transcript', 'media' or 'video', got {o:?}");
        }
    }
    if !db.exists() {
        bail!("{} not found — run fbgraph-ingest first", db.display());
    }

    let g = graph::Graph::load(&db)?;
    println!("loaded {} nodes, {} edges", g.nodes.len(), g.edges.len());

    let media = media.canonicalize().unwrap_or(media);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1500.0, 950.0])
            .with_title("Facebook Knowledge Graph"),
        ..Default::default()
    };

    eframe::run_native(
        "fbgraph",
        options,
        Box::new(move |cc| {
            let mut a = app::App::new(cc, g, media);
            if let Some(name) = &select {
                if a.select_by_name(name) {
                    match open.as_deref() {
                        Some("transcript") => a.open_selected_transcript(),
                        Some("media") => a.open_selected_media(false),
                        Some("video") => a.open_selected_media(true),
                        _ => {}
                    }
                } else {
                    eprintln!("no node matching {name:?}");
                }
            }
            Ok(Box::new(a))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
