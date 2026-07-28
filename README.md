# FacebookDownloadViewer

Builds a knowledge graph from a Facebook data export and explores it in a native
Rust desktop app.

## Usage

```sh
# 1. Extract every archive into one merged tree. `-n` guards the 0-byte stub each
#    archive carries at its root. Expect roughly half the zips' size on disk.
mkdir -p export
for f in *.zip; do unzip -n -q "$f" -d export/; done

# 2. Build the graph  (~3s for a 650k-message export)
cargo run --release -p fbgraph-ingest -- --export export --out graph.db

# 3. Explore it
cargo run --release -p fbgraph-ui -- --db graph.db --media export
```

Or download a release archive, which ships both binaries plus ffmpeg — unpack and run,
nothing to install.

`fbgraph-ui` takes `--select <name>` to open focused on a node, and `--open
transcript|media|video` to jump straight into that node's conversation, media browser, or
most recent video.

Video playback needs `ffmpeg` and `ffprobe` on `PATH`; everything else is self-contained.

Controls: drag to pan, scroll to zoom (about the cursor), drag a node to reposition
it, click to select. Selecting dims everything except the node and its neighbours.

## Reading conversations

The right panel has **Details** and **Transcript** tabs. A person's pane lists their
conversations — clicking one opens its transcript; clicking a name inside a transcript
selects that person, so navigation runs both ways. A message search hit opens the
conversation at that moment.

Threads run to 142,579 messages, so the transcript holds a window of ~300 rows and
extends as you reach either end rather than loading a whole conversation.

Clicking any thumbnail opens a full-size lightbox with a filmstrip gallery down the side:
← / → or scroll to page, click a thumbnail to jump, Home/End for the ends, Esc to close.
Images are fitted to the stage, scaled **up** as well as down.

**Video plays in place**, with audio, a scrub bar and play/pause/mute. There is no
external player involved, though `open externally ↗` is still there for anything the
decoder cannot handle.

**↩ show in chat** on any item opens the conversation at the message that carried it,
with that message ringed and scrolled into view — the return leg of media-to-chat
navigation. 32,121 of the indexed files carry that backlink (1,560 of 1,572 videos); the
rest are loose files on disk that no message referenced, and the button is disabled with
a reason.

Two things there are easy to get wrong. The filmstrip builds only the rows actually on
screen, so a 5,500-photo thread costs the same as a 10-photo one. And decoded textures
are released once they are neither near the selection nor on the filmstrip — but the
release is *deferred to the start of the next frame*. Freeing mid-frame destroys a
texture before wgpu submits the draw commands referencing it, which is a validation error
and a hard crash (`Texture with 'egui_texid_Managed(n)' label has been destroyed`).

### How video works

`crates/ui/src/video.rs` drives the `ffmpeg` **CLI** rather than linking libav. That is a
deliberate choice: this machine ships libavcodec 62, far ahead of what the `ffmpeg-next`
bindings support, and the CLI approach has no build-time dependency at all — it needs
`ffmpeg` and `ffprobe` on `PATH` and nothing else.

`ffprobe` reports the stream's shape, then two `ffmpeg` processes stream raw RGBA frames
and raw s16le PCM into pipes; a worker thread reads frames into a bounded channel and the
UI uploads them into one reused texture. `rawvideo` carries no timestamps, so presentation
time comes from the frame index and the stream's frame rate against a wall clock. Audio is
a separate rodio sink fed from the same source offset, so seeking restarts both.

Frames are scaled to a 1280px longest edge in ffmpeg — full-resolution phone video is far
more pixels than the stage needs, and the copy cost shows up as dropped frames. Moving off
a video, closing the viewer, or seeking all drop the `Player`, whose `Drop` kills both
child processes.

## Layout

| Crate | Role |
|---|---|
| `crates/core` | Export schemas, mojibake repair, title/system-message parsing, graph model |
| `crates/ingest` | `export/` → `graph.db` |
| `crates/ui` | egui/wgpu explorer, transcript reader, media lightbox |

## Two things about the export that drive the design

**Facebook double-encodes UTF-8.** `Priya’s 21st` is stored as `Priyaâ€™s 21st`:
the three UTF-8 bytes of `’` each escaped as a separate `\u00XX` codepoint. Every
string is repaired by `core::text::fix_mojibake` at the deserialisation boundary.
Without it, names, emoji and message bodies are all garbled.

**People have no stable IDs.** Outside thread directory names the export identifies
people only by display name, so identity is keyed on the normalised name. This is
lossy in both directions — someone who changed their name appears twice, two people
sharing a name merge — and the `alias` table records every spelling seen so the
damage is at least inspectable.

**Messenger writes its own events into the messages array.** `"Bruno Kraus added Felix
Adeyemi to the group."`, `"Nadia reacted ❤ to your message"` and `"You missed a call from
John."` carry exactly the same JSON fields as real messages — there is no type
discriminator, so `core::system` classifies them by text. 12,192 of 658,730 rows (2.0%)
are events rather than speech; they are tagged `system`/`reaction`, excluded from every
message count, and shown dimmed in transcripts rather than deleted, so a misclassification
stays visible.

Precision is the whole difficulty there: `"just joined the chat to watch the chaos"`,
`"thats the only song I voted for"` and `"I saw you reacted to it"` are genuine messages
that looser patterns swallow. The patterns require a trailing full stop and bound the
actor capture to `[^.!?]{1,60}?` so a sentence cannot pose as a name; the false positives
above are pinned as regression tests.

## Data model

Nodes: `Person`, `Thread`, `Group`, `Event`, `Page`, `Place`, `App`.

Edges are aggregated, with weights and an active time span: `MESSAGED_IN` carries a
chat-message count, `CO_PARTICIPANT` a shared-conversation score. Reactions are stored
per-message in a `reaction` table (25,520 of them) so a transcript can show who reacted
with what, as well as folded into `REACTED_TO` edges. Sources are listed in
`ingest/src/sources.rs`; a lot of the person-to-person structure exists only as
English sentences in `title` fields (`"Alex Morgan commented on Dana Okonkwo's
post."`), parsed by `core::titles`.

`CO_PARTICIPANT` is the edge that reveals social clusters. It is weighted
`1 / ln(participants + 1)` per shared thread, and skipped entirely above 25
participants — the largest threads here are 250-member spam blasts where sharing a
thread means nothing.

Ingest prints a summary of what it could not interpret (unparsed titles, absent
files, multi-spelling nodes) rather than silently dropping it.

## Scope

The social graph only. Ads, off-Meta activity, search history, items viewed,
notifications, security/login records, devices and preferences are all present in
the export and deliberately not ingested — they are time-series logs that produce
isolated nodes rather than connections.
