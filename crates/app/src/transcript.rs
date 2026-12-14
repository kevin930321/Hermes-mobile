//! Transcript items → interface rows.
//!
//! A reply is cut into one row per Markdown block. A turn's work (its reasoning, its tool calls
//! and the commentary written between them) is folded behind one header row, "Worked for 12s ·
//! 4 tools", closed until the person opens it; while the turn runs the header names the live step.
//! Which rows are open lives here, in data, so live updates and scrolling never lose it.

use crate::{Row, TableCell, TableLine};
use hermes_core::markdown::{parse_blocks, sanitize_inline, strip_inline, Align, Block};
use hermes_core::model::{file_name, media_parts, MediaPart};
use hermes_core::{Item, ItemKind, ToolStatus};
use slint::{ModelRc, StyledText, VecModel};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

/// Lines of a tool's output shown when it is opened; the gateway keeps the rest.
const TOOL_LINES: usize = 40;

pub fn rich(text: &str) -> StyledText {
    StyledText::from_markdown(&sanitize_inline(text)).unwrap_or_else(|_| StyledText::from_plain_text(text))
}

fn row(kind: i32, gap: i32) -> Row {
    Row { kind, gap, ..Default::default() }
}

/// Seconds as the desktop app writes a duration: `12s`, `3m 5s`, `1h 2m`.
pub fn elapsed(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    }
}

/// Roughly how wide `text` sets in the interface font at `size` px: enough to share a table's
/// width out between its columns, not to place glyphs.
pub fn text_width(text: &str, size: f32) -> f32 {
    text.chars()
        .map(|c| {
            let em = match c {
                ' ' => 0.28,
                'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 0.3,
                'm' | 'w' | 'M' | 'W' => 0.85,
                'A'..='Z' => 0.66,
                'a'..='z' | '0'..='9' => 0.55,
                c if (c as u32) >= 0x1100 => 1.0,
                _ => 0.5,
            };
            em * size
        })
        .sum()
}

/// Narrowest and widest a column is drawn at its natural size, in px; wider text wraps.
const COLUMN_MIN: f32 = 64.0;
/// The narrowest any column wraps to.
const COLUMN_LEAST: f32 = 48.0;
const COLUMN_MAX: f32 = 280.0;
/// The cell's horizontal padding (10px each side).
const CELL_PADDING: f32 = 20.0;

/// A table's rows, its natural width and the narrowest it wraps to (px at 100% text size).
pub fn table(rows: &[Vec<String>], align: &[Align]) -> (Vec<TableLine>, f32, f32) {
    let cols = align.len().max(rows.first().map(Vec::len).unwrap_or(0));
    let mut weights = vec![COLUMN_MIN; cols];
    let mut least = vec![COLUMN_LEAST; cols];
    for (r, cells) in rows.iter().enumerate() {
        let size = if r == 0 { 12.5 * 1.06 } else { 13.5 };
        for (c, cell) in cells.iter().enumerate().take(cols) {
            let plain = strip_inline(cell);
            let natural = text_width(&plain, size) + CELL_PADDING + 2.0;
            weights[c] = weights[c].max(natural.min(COLUMN_MAX));
            // A word does not break, so the longest one is as narrow as the column can get;
            // CJK text breaks anywhere and needs only a few characters.
            let word = plain
                .split_whitespace()
                .map(|w| if w.chars().any(|ch| (ch as u32) >= 0x1100) { text_width(&w.chars().take(3).collect::<String>(), size) } else { text_width(w, size) })
                .fold(0.0, f32::max);
            least[c] = least[c].max((word + CELL_PADDING + 2.0).min(COLUMN_MAX));
        }
    }
    for c in 0..cols {
        least[c] = least[c].min(weights[c]);
    }
    let lines = rows
        .iter()
        .enumerate()
        .map(|(r, cells)| {
            let cells: Vec<TableCell> = (0..cols)
                .map(|c| {
                    let text = cells.get(c).map(|t| t.trim()).unwrap_or("");
                    TableCell {
                        text: if r == 0 && !text.is_empty() { rich(&format!("**{}**", strip_inline(text))) } else { rich(text) },
                        weight: weights[c],
                        least: least[c],
                        align: match align.get(c).copied().unwrap_or_default() {
                            Align::Left => 0,
                            Align::Center => 1,
                            Align::Right => 2,
                        },
                    }
                })
                .collect();
            TableLine { cells: ModelRc::new(VecModel::from(cells)), header: r == 0 }
        })
        .collect();
    (lines, weights.iter().sum(), least.iter().sum())
}

/// One tool call as the webapp words it: a verb for its kind, then what it acted on
/// ("Ran ls -la docs/launch", "Explored src/main.rs").
pub fn tool_line(title: &str, detail: &str, running: bool, zh: bool) -> String {
    let name = title.trim().replace(' ', "_");
    let (past, present, past_zh, present_zh) = match name.as_str() {
        "terminal" | "execute_code" | "run_command" | "shell" => ("Ran", "Running", "已執行", "執行中"),
        "read_file" | "list_files" | "search_files" => ("Explored", "Exploring", "已瀏覽", "瀏覽中"),
        "web_search" | "session_search_recall" => ("Searched", "Searching", "已搜尋", "搜尋中"),
        "browser_navigate" => ("Opened", "Opening", "已開啟", "開啟中"),
        "web_extract" => ("Read", "Reading", "已讀取", "讀取中"),
        "delegate_task" => ("Delegated", "Delegating", "已委派", "委派中"),
        "vision_analyze" => ("Analyzed", "Analyzing", "已分析", "分析中"),
        "write_file" | "patch" | "edit_file" | "apply_patch" | "str_replace" => ("Edited", "Editing", "已編輯", "編輯中"),
        _ => ("", "", "", ""),
    };
    // A detail is `key: value` when it came from the arguments; the value is what reads.
    let detail = detail.trim();
    let value = match detail.split_once(": ") {
        Some((key, value)) if !key.is_empty() && !key.contains(' ') && key.len() <= 24 => value,
        _ => detail,
    };
    let value: String = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let verb = match (zh, running) {
        (false, false) => past,
        (false, true) => present,
        (true, false) => past_zh,
        (true, true) => present_zh,
    };
    if verb.is_empty() {
        // A tool without a verb of its own keeps its label, then what it acted on.
        if value.is_empty() { title.to_string() } else { format!("{title} {value}") }
    } else if value.is_empty() {
        format!("{verb} {title}")
    } else {
        format!("{verb} {value}")
    }
}

fn tool_output(text: &str) -> String {
    let mut lines = text.lines();
    let shown: Vec<&str> = lines.by_ref().take(TOOL_LINES).collect();
    let more = lines.count();
    let mut out = shown.join("\n");
    if more > 0 {
        out.push_str(&format!("\n… {more} more lines"));
    }
    out
}

/// How one item is shown.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Shape {
    /// The very first row of the conversation: no space above it.
    pub first: bool,
    /// The space above the item's first row, where its place in the turn decides it.
    pub lead: Option<i32>,
    pub open: bool,
    pub nested: bool,
    pub zh: bool,
}

pub fn item_key(item: &Item) -> String {
    format!("i:{}", item.id)
}

/// The rows one transcript item renders as.
pub fn rows_for(item: &Item, shape: Shape) -> Vec<Row> {
    let lead = |gap: i32, nested_gap: i32| {
        if let Some(gap) = shape.lead {
            gap
        } else if shape.first {
            0
        } else if shape.nested {
            nested_gap
        } else {
            gap
        }
    };
    let mut rows = match item.kind {
        // 30px between turns (`--portal-conversation-turn-gap`).
        ItemKind::User => {
            let mut rows = Vec::new();
            if !item.text.is_empty() || item.attachments.is_empty() {
                // Clamped to one line on a phone, with a toggle to open it, as the webapp's touch bubble.
                let long = item.text.contains('\n') || text_width(&item.text, 14.0) > 318.0;
                rows.push(Row {
                    text: item.text.as_str().into(),
                    key: item_key(item).into(),
                    extra: clock(item.timestamp).into(),
                    level: i32::from(long),
                    open: shape.open,
                    ..row(0, lead(30, 30))
                });
            }
            // What came with the message: one line each under the bubble, as the webapp has it.
            for reference in &item.attachments {
                let (kind, value) = reference.split_once(':').unwrap_or(("file", reference.as_str()));
                let openable = matches!(kind, "file" | "image") && (value.starts_with('/') || value.starts_with("~/"));
                let gap = if rows.is_empty() { lead(30, 30) } else { 4 };
                if kind == "image" || (kind == "file" && is_picture(value)) {
                    // Its picture, on the person's side.
                    rows.push(Row { text: file_name(value).into(), aux: value.into(), level: 1, ..row(17, gap.max(6)) });
                    continue;
                }
                rows.push(Row {
                    text: if openable { value.into() } else { file_name(value).into() },
                    aux: if openable { value.into() } else { Default::default() },
                    level: if kind == "image" { 1 } else { 0 },
                    ..row(16, gap)
                });
            }
            rows
        }
        ItemKind::Assistant => {
            let mut rows = Vec::new();
            let mut previous_list = false;
            let mut previous_heading = false;
            // Files the reply hands over (`MEDIA:` lines) become cards where it placed them.
            let blocks: Vec<Result<Block, String>> = media_parts(&item.text)
                .into_iter()
                .flat_map(|part| match part {
                    MediaPart::Text(text) => parse_blocks(&text).into_iter().map(Ok).collect::<Vec<_>>(),
                    MediaPart::File(path) => vec![Err(path)],
                })
                .collect();
            for block in blocks {
                let block = match block {
                    Ok(block) => block,
                    Err(path) => {
                        let gap = if rows.is_empty() { lead(28, 20) } else { 12 };
                        // A picture shows itself; anything else is a card to open or save.
                        let kind = if is_picture(&path) { 17 } else { 15 };
                        rows.push(Row { text: file_name(&path).into(), aux: path.into(), ..row(kind, gap) });
                        previous_list = false;
                        previous_heading = false;
                        continue;
                    }
                };
                // Under the prompt's actions, 12px between blocks, 8px after a heading or a list.
                let gap = if rows.is_empty() {
                    lead(28, 20)
                } else if previous_list || previous_heading {
                    8
                } else {
                    12
                };
                let is_list = matches!(block, Block::ListItem { .. });
                let is_heading = matches!(block, Block::Heading { .. });
                let r = match block {
                    Block::Paragraph(text) => Row { rich: rich(&text), ..row(1, gap) },
                    Block::Heading { level, text } => {
                        Row { text: strip_inline(&text).into(), level: level as i32, ..row(2, if rows.is_empty() { gap } else { 20 }) }
                    }
                    Block::Code { lang, text } => Row { text: text.into(), aux: lang.into(), ..row(3, gap) },
                    Block::ListItem { marker, depth, text } => {
                        Row { rich: rich(&text), aux: marker.into(), level: depth as i32, ..row(4, if previous_list { 2 } else { gap }) }
                    }
                    Block::Quote(text) => Row { rich: rich(&text), ..row(5, gap) },
                    Block::Rule => row(6, gap + 4),
                    Block::Table { rows: cells, align } => {
                        let (lines, width, narrowest) = table(&cells, &align);
                        Row { table: ModelRc::new(VecModel::from(lines)), table_width: width, table_least: narrowest, ..row(11, gap) }
                    }
                };
                previous_list = is_list;
                previous_heading = is_heading;
                rows.push(r);
            }
            if let Some(last) = rows.last_mut() {
                last.busy = item.streaming;
            }
            rows
        }
        ItemKind::Thinking => {
            let label = match (item.streaming, shape.zh) {
                (true, false) => "Thinking",
                (true, true) => "思考中",
                (false, false) => "Thought",
                (false, true) => "已思考",
            };
            // Folded, the reasoning reads as one line: "Thought" and the start of it.
            let snippet: String = item.text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect();
            vec![Row {
                text: item.text.trim().into(),
                aux: label.into(),
                extra: snippet.into(),
                busy: item.streaming,
                key: item_key(item).into(),
                open: shape.open,
                ..row(8, lead(14, 20))
            }]
        }
        ItemKind::Tool => {
            let running = item.status == ToolStatus::Running;
            vec![Row {
                text: tool_line(&item.title, &item.detail, running, shape.zh).into(),
                extra: tool_output(&item.text).into(),
                level: match item.status {
                    ToolStatus::Running => 0,
                    ToolStatus::Done => 1,
                    ToolStatus::Failed => 2,
                },
                busy: item.streaming,
                key: item_key(item).into(),
                open: shape.open,
                ..row(7, lead(8, 20))
            }]
        }
        ItemKind::Subagent => {
            let mut detail = item.detail.clone();
            if let Some(seconds) = item.duration.filter(|s| *s >= 1.0) {
                let took = elapsed(seconds);
                detail = if detail.is_empty() { took } else { format!("{detail} · {took}") };
            }
            vec![Row {
                text: if item.title.is_empty() { "subagent".into() } else { item.title.as_str().into() },
                aux: detail.into(),
                extra: item.text.trim().into(),
                level: match item.status {
                    ToolStatus::Running => 0,
                    ToolStatus::Done => 1,
                    ToolStatus::Failed => 2,
                },
                busy: item.streaming,
                key: item_key(item).into(),
                open: shape.open,
                ..row(14, lead(8, 20))
            }]
        }
        ItemKind::Notice => vec![Row { text: item.text.as_str().into(), ..row(9, lead(18, 20)) }],
        ItemKind::Error => vec![Row { text: item.text.as_str().into(), ..row(10, lead(14, 20)) }],
    };
    for r in rows.iter_mut() {
        r.nested = shape.nested;
    }
    rows
}

/// What the transcript knows beyond its items.
pub struct Context<'a> {
    pub expanded: &'a HashSet<String>,
    /// The open conversation has a turn running.
    pub running: bool,
    /// The running turn's status line ("Preparing read file…").
    pub status: &'a str,
    pub zh: bool,
}

/// Rows with a stamp each: two rows with the same stamp are the same, so only rows whose stamp
/// changed need to be given to the interface again.
pub struct Rendered {
    pub rows: Vec<Row>,
    pub stamps: Vec<u64>,
    /// The last turn is running and its work is folded behind a live header.
    pub live_group: bool,
}

/// A file a conversation shows as a picture.
pub fn is_picture(path: &str) -> bool {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif")
}

/// A message's time as the device shows it: `14:05` today, `12/3 14:05` before.
pub fn clock(timestamp: f64) -> String {
    use chrono::{Local, TimeZone};
    if timestamp <= 0.0 {
        return String::new();
    }
    let Some(at) = Local.timestamp_opt(timestamp as i64, 0).single() else { return String::new() };
    if at.date_naive() == Local::now().date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%-m/%-d %H:%M").to_string()
    }
}

fn stamp(parts: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

/// Rows already built for an item, by item id: rebuilt only when the item or its shape changes.
#[derive(Default)]
pub struct Cache {
    entries: HashMap<u64, (u64, Shape, Vec<Row>)>,
}

impl Cache {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn rows(&mut self, item: &Item, rev: u64, shape: Shape) -> &[Row] {
        let fresh = matches!(self.entries.get(&item.id), Some((r, s, _)) if *r == rev && *s == shape);
        if !fresh {
            self.entries.insert(item.id, (rev, shape, rows_for(item, shape)));
        }
        &self.entries[&item.id].2
    }

    /// Forget items that are no longer in the transcript.
    pub fn retain(&mut self, items: &[Item]) {
        let ids: HashSet<u64> = items.iter().map(|i| i.id).collect();
        self.entries.retain(|id, _| ids.contains(id));
    }
}

fn is_work(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Thinking | ItemKind::Tool | ItemKind::Subagent)
}

/// Lay the transcript out. `revs[i]` changes whenever `items[i]` does.
pub fn render(items: &[Item], revs: &[u64], ctx: &Context, cache: &mut Cache) -> Rendered {
    let mut out = Rendered { rows: Vec::new(), stamps: Vec::new(), live_group: false };
    let n = items.len();
    let push_item = |out: &mut Rendered, cache: &mut Cache, k: usize, nested: bool, lead: Option<i32>| {
        let item = &items[k];
        let open = ctx.expanded.contains(&item_key(item));
        let first = k == 0 && !nested;
        let shape = Shape { first, lead: if first { None } else { lead }, open, nested, zh: ctx.zh };
        for (b, r) in cache.rows(item, revs[k], shape).iter().enumerate() {
            out.stamps.push(stamp((item.id, revs[k], shape, b)));
            out.rows.push(r.clone());
        }
    };

    // Under a turn's finished reply: copy, and on the last turn, retry.
    let actions = |out: &mut Rendered, from: usize, end: usize| {
        if ctx.running && end == n {
            return;
        }
        let Some(k) = (from..end).rev().find(|&k| items[k].kind == ItemKind::Assistant) else {
            return;
        };
        if items[k].streaming || items[k].text.trim().is_empty() {
            return;
        }
        let key = item_key(&items[k]);
        let level = i32::from(end == n);
        out.stamps.push(stamp((&key, revs[k], "actions", level)));
        out.rows.push(Row { key: key.as_str().into(), level, ..row(13, 0) });
    };

    let mut start = 0;
    while start < n {
        // A turn: a prompt and everything until the next one.
        let mut end = start + 1;
        while end < n && items[end].kind != ItemKind::User {
            end += 1;
        }
        let last_work = (start..end).rev().find(|&k| is_work(items[k].kind));
        // The reply sits under the prompt's actions; every later block keeps its own gap.
        let after_prompt = |k: usize| if k == start + 1 && items[start].kind == ItemKind::User { Some(28) } else { None };
        let Some(hi) = last_work else {
            for k in start..end {
                push_item(&mut out, cache, k, false, after_prompt(k));
            }
            actions(&mut out, start, end);
            start = end;
            continue;
        };
        // The work starts at the first step, or at commentary written before a later step.
        let lo = (start..=hi).find(|&k| is_work(items[k].kind) || items[k].kind == ItemKind::Assistant).unwrap_or(hi);
        for k in start..lo {
            push_item(&mut out, cache, k, false, after_prompt(k));
        }

        let key = format!("g:{}", items[lo].id);
        let open = ctx.expanded.contains(&key);
        let answered = (hi + 1..end).any(|k| items[k].kind == ItemKind::Assistant);
        let live = ctx.running && end == n && !answered;
        let tools = (lo..=hi).filter(|&k| items[k].kind == ItemKind::Tool).count();
        let failed = (lo..=hi).any(|k| items[k].kind == ItemKind::Error || (items[k].kind == ItemKind::Tool && items[k].status == ToolStatus::Failed));

        let (label, detail) = if live {
            let step = &items[hi];
            let current = if !ctx.status.is_empty() {
                ctx.status.to_string()
            } else if step.kind == ItemKind::Tool {
                if step.detail.is_empty() {
                    step.title.clone()
                } else {
                    format!("{} {}", step.title, step.detail)
                }
            } else if ctx.zh {
                "思考中".to_string()
            } else {
                "Thinking".to_string()
            };
            ((if ctx.zh { "工作中" } else { "Working" }).to_string(), current)
        } else {
            let began = if items[start].kind == ItemKind::User { items[start].timestamp } else { items[lo].timestamp };
            let ended = if hi + 1 < end {
                items[hi + 1].timestamp
            } else {
                (lo..=hi).map(|k| items[k].timestamp + items[k].duration.unwrap_or(0.0)).fold(0.0, f64::max)
            };
            let took = ended - began;
            let label = match (took >= 1.0, ctx.zh) {
                (true, false) => format!("Worked for {}", elapsed(took)),
                (true, true) => format!("工作了 {}", elapsed(took)),
                (false, false) => "Worked".to_string(),
                (false, true) => "已工作".to_string(),
            };
            (label, String::new())
        };
        // The webapp's header names only the time; the steps are one tap away.
        let _ = tools;
        let count = String::new();
        let header = Row {
            text: label.as_str().into(),
            aux: detail.as_str().into(),
            extra: count.as_str().into(),
            level: if live {
                0
            } else if failed {
                2
            } else {
                1
            },
            key: key.as_str().into(),
            open,
            ..row(
                12,
                if lo == 0 {
                    0
                } else if lo == start + 1 && items[start].kind == ItemKind::User {
                    28
                } else {
                    20
                },
            )
        };
        out.stamps.push(stamp((&key, &label, &detail, &count, header.level, open, header.gap)));
        out.rows.push(header);
        out.live_group |= live;
        if open {
            for k in lo..=hi {
                push_item(&mut out, cache, k, true, if k == lo { Some(4) } else { None });
            }
        }
        for k in hi + 1..end {
            let lead = if k == hi + 1 { Some(if open { 20 } else { 4 }) } else { None };
            push_item(&mut out, cache, k, false, lead);
        }
        actions(&mut out, hi + 1, end);
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::model::Transcript;
    use serde_json::json;

    fn turn_with_tools(t: &mut Transcript, done: bool) {
        t.push_user("list files");
        t.apply_event("message.start", &json!({}));
        t.apply_event("reasoning.delta", &json!({"text": "need ls"}));
        t.apply_event("message.delta", &json!({"text": "Let me look."}));
        t.apply_event("tool.start", &json!({"tool_id": "t1", "name": "run_command", "context": "ls"}));
        t.apply_event("tool.complete", &json!({"tool_id": "t1", "name": "run_command", "result_text": "a.txt"}));
        if done {
            t.apply_event("message.delta", &json!({"text": "One file.\n\n| a | b |\n|---|--:|\n| 1 | 2 |"}));
            t.apply_event("message.complete", &json!({"status": "complete"}));
        }
    }

    fn draw(t: &Transcript, expanded: &HashSet<String>, running: bool) -> Rendered {
        let revs: Vec<u64> = t.items.iter().map(|_| 1).collect();
        render(&t.items, &revs, &Context { expanded, running, status: "", zh: false }, &mut Cache::default())
    }

    #[test]
    fn a_turns_work_is_folded_behind_one_header() {
        let mut t = Transcript::new();
        turn_with_tools(&mut t, true);
        let closed = draw(&t, &HashSet::new(), false);
        let kinds: Vec<i32> = closed.rows.iter().map(|r| r.kind).collect();
        // prompt · folded work · the answer's paragraph and table · copy/retry
        assert_eq!(kinds, vec![0, 12, 1, 11, 13]);
        assert_eq!(closed.rows[4].level, 1);
        assert!(closed.rows[0].key.starts_with("i:"));
        assert_eq!(closed.rows[1].extra, "");
        assert_eq!(closed.rows[1].gap, 28);
        assert_eq!(closed.rows[2].gap, 4);
        assert_eq!(closed.rows[1].level, 1);
        assert!(!closed.rows[1].open);
        assert!(!closed.live_group);

        let key = closed.rows[1].key.to_string();
        let open = draw(&t, &HashSet::from([key]), false);
        let kinds: Vec<(i32, bool)> = open.rows.iter().map(|r| (r.kind, r.nested)).collect();
        // thinking, the commentary and the tool call appear inside the group
        assert_eq!(kinds, vec![(0, false), (12, false), (8, true), (1, true), (7, true), (1, false), (11, false), (13, false)]);
        assert_eq!(open.rows[2].aux, "Thought");
        assert_eq!(open.rows[2].extra, "need ls");
        assert_eq!((open.rows[2].gap, open.rows[3].gap, open.rows[4].gap, open.rows[5].gap), (4, 20, 20, 20));
        assert_eq!(open.rows[4].text, "Ran ls");
    }

    #[test]
    fn a_running_turn_names_its_live_step() {
        let mut t = Transcript::new();
        turn_with_tools(&mut t, false);
        t.apply_event("tool.start", &json!({"tool_id": "t2", "name": "read_file", "context": "README.md"}));
        let live = draw(&t, &HashSet::new(), true);
        let header = &live.rows[1];
        assert_eq!((header.kind, header.level), (12, 0));
        assert_eq!(header.text, "Working");
        assert_eq!(header.aux, "read file README.md");
        assert!(live.live_group);
        assert_eq!(live.rows.len(), 2);
    }

    #[test]
    fn attachments_and_handed_files_render_as_their_own_rows() {
        let mut t = Transcript::new();
        t.load_history(&[
            json!({"role": "user", "text": "@file:/h/a/report.md\n\nRead it\n\n--- Attached Context ---\n\n@file:/h/a/report.md\n```markdown\n# Long\n```"}),
            json!({"role": "assistant", "text": "Done:\n\nMEDIA:/h/out/summary.md\n\n## After"}),
        ]);
        let r = draw(&t, &HashSet::new(), false);
        let kinds: Vec<i32> = r.rows.iter().map(|r| r.kind).collect();
        // bubble · its file · paragraph · the handed-over file · heading · copy/retry
        assert_eq!(kinds, vec![0, 16, 1, 15, 2, 13]);
        assert_eq!(r.rows[0].text, "Read it");
        assert_eq!(r.rows[1].aux, "/h/a/report.md");
        assert_eq!(r.rows[3].text, "summary.md");
        assert_eq!(r.rows[3].aux, "/h/out/summary.md");
    }

    #[test]
    fn pictures_show_inline_on_both_sides() {
        let mut t = Transcript::new();
        t.load_history(&[
            json!({"role": "user", "text": "Look\n\n[Image attached: /h/u/IMG_1.png]\n[screenshot]"}),
            json!({"role": "assistant", "text": "Here:\n\nMEDIA:/h/assets/avatar.png"}),
        ]);
        let r = draw(&t, &HashSet::new(), false);
        let rows: Vec<(i32, i32)> = r.rows.iter().map(|r| (r.kind, r.level)).collect();
        assert_eq!(rows[..4], [(0, 0), (17, 1), (1, 0), (17, 0)]);
        assert_eq!(r.rows[3].aux, "/h/assets/avatar.png");
    }

    #[test]
    fn plain_replies_are_not_grouped() {
        let mut t = Transcript::new();
        t.push_user("hi");
        t.apply_event("message.delta", &json!({"text": "Hello"}));
        let r = draw(&t, &HashSet::new(), false);
        assert_eq!(r.rows.iter().map(|r| r.kind).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(r.rows[0].gap, 0);
    }

    #[test]
    fn stamps_change_only_where_rows_change() {
        let mut t = Transcript::new();
        turn_with_tools(&mut t, true);
        let a = draw(&t, &HashSet::new(), false);
        let b = draw(&t, &HashSet::new(), false);
        assert_eq!(a.stamps, b.stamps);
        let mut revs: Vec<u64> = t.items.iter().map(|_| 1).collect();
        *revs.last_mut().unwrap() = 2;
        let c = render(&t.items, &revs, &Context { expanded: &HashSet::new(), running: false, status: "", zh: false }, &mut Cache::default());
        assert_eq!(a.stamps[..2], c.stamps[..2]);
        assert_ne!(a.stamps[2..], c.stamps[2..]);
    }

    #[test]
    fn tables_share_width_by_content() {
        let rows = vec![vec!["Area".to_string(), "Status".to_string()], vec!["Rail".to_string(), "A much longer status line that will wrap".to_string()]];
        let (lines, width, narrowest) = table(&rows, &[Align::Left, Align::Right]);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].header && !lines[1].header);
        use slint::Model;
        let first = lines[0].cells.row_data(0).unwrap();
        let second = lines[0].cells.row_data(1).unwrap();
        assert_eq!(first.weight, COLUMN_MIN);
        assert!(second.weight > first.weight && second.weight <= COLUMN_MAX);
        assert_eq!(second.align, 2);
        assert!((width - (first.weight + second.weight)).abs() < 0.01);
        // The long status wraps down to its longest word; the short column stays as it is.
        assert!(second.least < second.weight);
        assert!((narrowest - (first.least + second.least)).abs() < 0.01);
    }

    #[test]
    fn tool_lines_read_like_the_webapp() {
        assert_eq!(tool_line("terminal", "command: ls -la docs/launch", false, false), "Ran ls -la docs/launch");
        assert_eq!(tool_line("read file", "README.md", true, false), "Exploring README.md");
        assert_eq!(tool_line("todo", "", false, false), "todo");
        assert_eq!(tool_line("web search", "rust slint", false, true), "已搜尋 rust slint");
    }

    #[test]
    fn long_prompts_fold_to_one_line() {
        let mut t = Transcript::new();
        t.push_user("short");
        t.push_user(&"a fairly long prompt that goes on ".repeat(4));
        let r = draw(&t, &HashSet::new(), false);
        assert_eq!((r.rows[0].level, r.rows[1].level), (0, 1));
    }

    #[test]
    fn durations_read_like_the_desktop() {
        assert_eq!(elapsed(4.4), "4s");
        assert_eq!(elapsed(185.0), "3m 5s");
        assert_eq!(elapsed(3720.0), "1h 2m");
    }

    #[test]
    fn long_tool_output_is_cut() {
        let text: Vec<String> = (0..50).map(|n| format!("line {n}")).collect();
        let out = tool_output(&text.join("\n"));
        assert!(out.ends_with("… 10 more lines"));
        assert_eq!(out.lines().count(), 41);
    }
}
