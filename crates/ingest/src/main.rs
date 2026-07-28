//! Builds `graph.db` from an extracted Facebook data export.
//!
//!     fbgraph-ingest --export ~/Downloads/FacebookDownload/export --out graph.db

mod db;
mod messages;
mod sources;

use anyhow::{bail, Result};
use fbgraph_core::{EdgeKind, GraphBuilder, NodeKind};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

struct Args {
    export: PathBuf,
    out: PathBuf,
}

fn parse_args() -> Result<Args> {
    let mut export = None;
    let mut out = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--export" => export = it.next().map(PathBuf::from),
            "--out" => out = it.next().map(PathBuf::from),
            "-h" | "--help" => {
                println!("usage: fbgraph-ingest --export <dir> [--out graph.db]");
                std::process::exit(0);
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    let export = export.unwrap_or_else(|| PathBuf::from("export"));
    if !export.join("your_facebook_activity").is_dir() {
        bail!(
            "{} does not look like an extracted export (no your_facebook_activity/)",
            export.display()
        );
    }
    Ok(Args { export, out: out.unwrap_or_else(|| PathBuf::from("graph.db")) })
}

fn main() -> Result<()> {
    let args = parse_args()?;
    let t0 = Instant::now();
    let root = &args.export;

    let self_name = sources::self_name(root);
    println!("account owner: {self_name}");
    let mut g = GraphBuilder::new(&self_name);
    let mut rep = sources::Report::default();

    // Non-message sources first: they are small, and they seed people with the best
    // available spellings before the message pass adds the long tail.
    sources::profile(root, &mut g, &mut rep)?;
    sources::friends(root, &mut g, &mut rep)?;
    sources::pages(root, &mut g, &mut rep)?;
    sources::groups(root, &mut g, &mut rep)?;
    sources::comments(root, &mut g, &mut rep)?;
    sources::reactions(root, &mut g, &mut rep)?;
    sources::events(root, &mut g, &mut rep)?;
    sources::tags(root, &mut g, &mut rep)?;
    sources::places(root, &mut g, &mut rep)?;
    sources::posts(root, &mut g, &mut rep)?;
    println!("  non-message sources: {:.1}s", t0.elapsed().as_secs_f32());

    let t_msg = Instant::now();
    let files = sources::thread_files(root);
    let threads = messages::parse_threads(&files)?;
    let total_msgs: usize = threads.iter().map(|t| t.messages.len()).sum();
    println!(
        "  parsed {} threads, {} messages in {:.1}s",
        threads.len(),
        total_msgs,
        t_msg.elapsed().as_secs_f32()
    );

    let built = messages::build(&threads, &mut g);
    println!("  graph built: {} nodes, {} edges", g.nodes.len(), g.edge_count());
    message_kinds(&threads, built.reactions.len());

    let t_db = Instant::now();
    db::write(&args.out, &g, &built)?;
    let known: HashSet<String> = built.media.iter().map(|m| m.path.clone()).collect();
    let orphans = db::index_orphan_media(&args.out, root, &known)?;
    println!(
        "  wrote {} in {:.1}s ({} message media + {} other files indexed)",
        args.out.display(),
        t_db.elapsed().as_secs_f32(),
        built.media.len(),
        orphans
    );

    summary(&g, &rep);
    println!("\ndone in {:.1}s", t0.elapsed().as_secs_f32());
    Ok(())
}

/// How the message rows split between things people typed and Messenger's own events.
/// Printed because the split is derived from text patterns, so it deserves to be visible
/// on every run rather than assumed.
fn message_kinds(threads: &[messages::Thread], reactions: usize) {
    let mut chat = 0usize;
    let mut by_system: HashMap<&'static str, usize> = HashMap::new();
    for t in threads {
        for m in &t.messages {
            match m.system_kind() {
                None => chat += 1,
                Some(k) => *by_system.entry(k).or_default() += 1,
            }
        }
    }
    let system: usize = by_system.values().sum();
    println!(
        "  messages: {chat} chat, {system} system/reaction rows, \
         {reactions} attached reactions"
    );
    let mut top: Vec<_> = by_system.into_iter().collect();
    top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let line: Vec<String> = top.iter().map(|(k, n)| format!("{k} {n}")).collect();
    println!("    {}", line.join(" · "));
}

fn summary(g: &GraphBuilder, rep: &sources::Report) {
    println!("\n── nodes ──");
    for kind in NodeKind::ALL {
        let n = g.nodes.iter().filter(|x| x.kind == kind).count();
        if n > 0 {
            println!("  {:<8} {n:>7}", kind.as_str());
        }
    }

    println!("\n── edges ──");
    let mut by_kind: Vec<(EdgeKind, usize, f64)> = EdgeKind::ALL
        .iter()
        .map(|&k| {
            let (n, w) =
                g.edges().filter(|e| e.kind == k).fold((0, 0.0), |(n, w), e| (n + 1, w + e.weight));
            (k, n, w)
        })
        .filter(|(_, n, _)| *n > 0)
        .collect();
    by_kind.sort_by_key(|(_, n, _)| std::cmp::Reverse(*n));
    for (k, n, w) in by_kind {
        println!("  {:<22} {n:>7}  (total weight {w:.0})", k.as_str());
    }

    // Anything the export contained that this build could not interpret. Reported rather
    // than swallowed, so gaps in the title patterns stay visible.
    if !rep.missing_files.is_empty() {
        println!("\n── files not present in this export ──");
        for f in &rep.missing_files {
            println!("  {f}");
        }
    }

    if !rep.unmatched_titles.is_empty() {
        let total: usize = rep.unmatched_titles.values().sum();
        let mut top: Vec<_> = rep.unmatched_titles.iter().collect();
        top.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        println!("\n── unparsed titles: {total} across {} variants ──", rep.unmatched_titles.len());
        for (t, n) in top.iter().take(10) {
            println!("  {n:>4}  {}", truncate(t, 90));
        }
    }

    // Names seen spelled more than one way -- candidates for a manual merge later.
    let multi = g.aliases.values().filter(|v| v.len() > 1).count();
    if multi > 0 {
        println!("\n{multi} nodes were seen under more than one spelling (see `alias` table)");
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n).collect::<String>() + "…"
}
