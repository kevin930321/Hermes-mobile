//! A small block-level Markdown splitter for chat transcripts.
//!
//! The UI toolkit renders inline styling (emphasis, code spans, links) itself but has no block
//! elements, so replies are cut into blocks here: paragraphs, headings, fenced code, list items,
//! quotes, rules and tables. The splitter is forgiving by design: it runs on half-streamed text,
//! so an unclosed fence simply extends to the end of what has arrived.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Inline Markdown, lines joined with `\n`.
    Paragraph(String),
    Heading {
        level: u8,
        text: String,
    },
    Code {
        lang: String,
        text: String,
    },
    /// `marker` is the bullet (`•`) or the number as written (`3.`).
    ListItem {
        marker: String,
        depth: u8,
        text: String,
    },
    Quote(String),
    Rule,
    /// Rows of cells; the first row is the header.
    Table {
        rows: Vec<Vec<String>>,
        align: Vec<Align>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

fn column_alignments(separator: &str) -> Vec<Align> {
    table_cells(separator)
        .iter()
        .map(|c| match (c.starts_with(':'), c.ends_with(':')) {
            (true, true) => Align::Center,
            (false, true) => Align::Right,
            _ => Align::Left,
        })
        .collect()
}

fn fence_of(line: &str) -> Option<(char, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let t = &line[indent..];
    let ch = t.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let run = t.chars().take_while(|c| *c == ch).count();
    if run < 3 {
        return None;
    }
    let info = t[run..].trim();
    // A backtick fence's info string cannot contain a backtick (that is an inline code span).
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some((ch, run, info))
}

fn heading_of(line: &str) -> Option<(u8, String)> {
    let t = line.trim_start();
    let level = t.chars().take_while(|c| *c == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &t[level..];
    if !(rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim_end();
    Some((level as u8, text.to_string()))
}

fn is_rule(line: &str) -> bool {
    let t: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*') || t.chars().all(|c| c == '_'))
}

/// `(indent, marker, text)` when the line opens a list item.
fn list_item_of(line: &str) -> Option<(usize, String, &str)> {
    let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>();
    let t = line.trim_start();
    let mut chars = t.chars();
    let first = chars.next()?;
    if matches!(first, '-' | '*' | '+') {
        let rest = &t[1..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            let body = rest.trim_start();
            // Task list boxes read better as glyphs than as literal brackets.
            if let Some(b) = body.strip_prefix("[ ] ") {
                return Some((indent, "☐".into(), b));
            }
            if let Some(b) = body.strip_prefix("[x] ").or_else(|| body.strip_prefix("[X] ")) {
                return Some((indent, "☑".into(), b));
            }
            return Some((indent, "•".into(), body));
        }
        return None;
    }
    if first.is_ascii_digit() {
        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 9 {
            return None;
        }
        let after = &t[digits..];
        let delim = after.chars().next()?;
        if delim != '.' && delim != ')' {
            return None;
        }
        let rest = &after[1..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            return Some((indent, format!("{}.", &t[..digits]), rest.trim_start()));
        }
    }
    None
}

fn is_table_separator(line: &str) -> bool {
    let t = line.trim();
    if !t.contains('-') || !t.contains('|') {
        return false;
    }
    t.trim_matches('|').split('|').all(|cell| {
        let c = cell.trim();
        !c.is_empty() && c.trim_start_matches(':').trim_end_matches(':').chars().all(|ch| ch == '-') && c.contains('-')
    })
}

fn table_cells(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'|') {
            cur.push('|');
            chars.next();
        } else if c == '|' {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

/// Split Markdown source into display blocks.
pub fn parse_blocks(src: &str) -> Vec<Block> {
    let lines: Vec<&str> = src.lines().collect();
    let mut blocks: Vec<Block> = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    // Whether the previous block is a list item that a lazily indented line may continue.
    let mut list_open = false;
    let mut list_base_indent = 0usize;

    fn flush(para: &mut Vec<&str>, blocks: &mut Vec<Block>) {
        if !para.is_empty() {
            blocks.push(Block::Paragraph(para.join("\n")));
            para.clear();
        }
    }

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        if let Some((ch, run, info)) = fence_of(line) {
            flush(&mut para, &mut blocks);
            list_open = false;
            let lang = info.split_whitespace().next().unwrap_or("").to_string();
            let mut body: Vec<&str> = Vec::new();
            i += 1;
            while i < lines.len() {
                let l = lines[i];
                let t = l.trim();
                if t.chars().all(|c| c == ch) && t.chars().count() >= run && !t.is_empty() {
                    break;
                }
                body.push(l);
                i += 1;
            }
            i += 1; // the closing fence, or one past the end while the block is still streaming
            blocks.push(Block::Code { lang, text: body.join("\n") });
            continue;
        }

        if line.trim().is_empty() {
            flush(&mut para, &mut blocks);
            i += 1;
            continue;
        }

        if let Some((level, text)) = heading_of(line) {
            flush(&mut para, &mut blocks);
            list_open = false;
            blocks.push(Block::Heading { level, text });
            i += 1;
            continue;
        }

        if let Some((indent, marker, text)) = list_item_of(line) {
            // `* * *` and `- - -` are rules, not empty list items.
            if !is_rule(line) {
                flush(&mut para, &mut blocks);
                if !list_open {
                    list_base_indent = indent;
                }
                list_open = true;
                let depth = (indent.saturating_sub(list_base_indent) / 2).min(4) as u8;
                blocks.push(Block::ListItem { marker, depth, text: text.to_string() });
                i += 1;
                continue;
            }
        }

        if is_rule(line) {
            flush(&mut para, &mut blocks);
            list_open = false;
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }

        if line.trim_start().starts_with('>') {
            flush(&mut para, &mut blocks);
            list_open = false;
            let mut body: Vec<String> = Vec::new();
            while i < lines.len() && lines[i].trim_start().starts_with('>') {
                let t = lines[i].trim_start();
                let t = t[1..].strip_prefix(' ').unwrap_or(&t[1..]);
                body.push(t.to_string());
                i += 1;
            }
            blocks.push(Block::Quote(body.join("\n")));
            continue;
        }

        if line.contains('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1]) {
            flush(&mut para, &mut blocks);
            list_open = false;
            let align = column_alignments(lines[i + 1]);
            let mut rows = vec![table_cells(line)];
            i += 2;
            while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                rows.push(table_cells(lines[i]));
                i += 1;
            }
            // Every row gets the header's column count, so the grid stays rectangular.
            let cols = rows[0].len();
            for row in rows.iter_mut() {
                row.resize(cols, String::new());
            }
            let mut align = align;
            align.resize(cols, Align::Left);
            blocks.push(Block::Table { rows, align });
            continue;
        }

        // An indented line straight after a list item continues that item.
        if list_open && para.is_empty() && (line.starts_with("  ") || line.starts_with('\t')) {
            if let Some(Block::ListItem { text, .. }) = blocks.last_mut() {
                text.push('\n');
                text.push_str(line.trim());
                i += 1;
                continue;
            }
        }

        list_open = false;
        para.push(line.trim_end());
        i += 1;
    }
    flush(&mut para, &mut blocks);
    blocks
}

/// Prepare inline Markdown for a renderer that understands emphasis, code spans and links but
/// refuses raw HTML, images and footnotes: those are neutralised, code spans pass untouched.
pub fn sanitize_inline(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '`' => {
                let run = chars[i..].iter().take_while(|x| **x == '`').count();
                // Find a closing run of exactly the same length.
                let mut j = i + run;
                let mut close = None;
                while j < chars.len() {
                    if chars[j] == '`' {
                        let r = chars[j..].iter().take_while(|x| **x == '`').count();
                        if r == run {
                            close = Some(j);
                            break;
                        }
                        j += r;
                    } else {
                        j += 1;
                    }
                }
                match close {
                    Some(j) => {
                        out.extend(&chars[i..j + run]);
                        i = j + run;
                    }
                    None => {
                        // An unmatched run is literal text.
                        for _ in 0..run {
                            out.push_str("\\`");
                        }
                        i += run;
                    }
                }
            }
            '\\' => {
                out.push('\\');
                if i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    out.push('\\');
                    i += 1;
                }
            }
            '<' => {
                out.push_str("\\<");
                i += 1;
            }
            '!' if i + 1 < chars.len() && chars[i + 1] == '[' => {
                // An image becomes a plain link to it.
                i += 1;
            }
            '[' if i + 1 < chars.len() && chars[i + 1] == '^' => {
                out.push_str("\\[");
                i += 1;
            }
            '$' => {
                out.push_str("\\$");
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Inline Markdown reduced to plain text, for headings, table cells and previews.
pub fn strip_inline(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() => {
                out.push(chars[i + 1]);
                i += 2;
            }
            '*' | '`' | '~' => i += 1,
            '_' => {
                // Keep underscores inside words (snake_case); drop emphasis markers at word edges.
                let prev_alnum = i > 0 && chars[i - 1].is_alphanumeric();
                let next_alnum = i + 1 < chars.len() && chars[i + 1].is_alphanumeric();
                if prev_alnum && next_alnum {
                    out.push('_');
                }
                i += 1;
            }
            '!' if i + 1 < chars.len() && chars[i + 1] == '[' => i += 1,
            '[' => {
                // [text](url) -> text
                if let Some(close) = chars[i + 1..].iter().position(|x| *x == ']') {
                    let end = i + 1 + close;
                    if end + 1 < chars.len() && chars[end + 1] == '(' {
                        if let Some(paren) = chars[end + 2..].iter().position(|x| *x == ')') {
                            out.push_str(&strip_inline(&chars[i + 1..end].iter().collect::<String>()));
                            i = end + 2 + paren + 1;
                            continue;
                        }
                    }
                }
                out.push('[');
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// A table laid out as monospace text: padded columns, a rule under the header.
pub fn table_text(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let plain: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|c| strip_inline(c)).collect()).collect();
    let width = |s: &str| s.chars().map(|c| if (c as u32) >= 0x1100 { 2 } else { 1 }).sum::<usize>();
    let mut widths = vec![0usize; cols];
    for row in &plain {
        for (k, cell) in row.iter().enumerate() {
            widths[k] = widths[k].max(width(cell));
        }
    }
    let mut out = String::new();
    for (n, row) in plain.iter().enumerate() {
        let mut line = String::new();
        for (k, w) in widths.iter().enumerate() {
            let cell = row.get(k).map(String::as_str).unwrap_or("");
            line.push_str(cell);
            if k + 1 < cols {
                line.push_str(&" ".repeat(w - width(cell) + 2));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
        if n == 0 && plain.len() > 1 {
            let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            out.push_str(&rule.join("  "));
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Block {
        Block::Paragraph(s.into())
    }

    #[test]
    fn paragraphs_and_headings() {
        let b = parse_blocks("# Title\n\nFirst line\nsecond line\n\n## Sub ##\ntext");
        assert_eq!(
            b,
            vec![Block::Heading { level: 1, text: "Title".into() }, p("First line\nsecond line"), Block::Heading { level: 2, text: "Sub".into() }, p("text"),]
        );
        assert_eq!(parse_blocks("#hashtag"), vec![p("#hashtag")]);
    }

    #[test]
    fn fenced_code_closed_and_streaming() {
        let b = parse_blocks("Run:\n```bash\nls -la\n\necho hi\n```\ndone");
        assert_eq!(b, vec![p("Run:"), Block::Code { lang: "bash".into(), text: "ls -la\n\necho hi".into() }, p("done")]);
        // Still streaming: the fence has not closed yet.
        let b = parse_blocks("```rust\nfn main() {");
        assert_eq!(b, vec![Block::Code { lang: "rust".into(), text: "fn main() {".into() }]);
        // Markdown inside a fence is not interpreted.
        let b = parse_blocks("~~~\n# not a heading\n- not a list\n~~~");
        assert_eq!(b, vec![Block::Code { lang: "".into(), text: "# not a heading\n- not a list".into() }]);
    }

    #[test]
    fn lists_nested_and_numbered() {
        let b = parse_blocks("1. **One** – first\n   continued\n2. Two\n   - inner\n- [x] done\n- [ ] todo");
        assert_eq!(
            b,
            vec![
                Block::ListItem { marker: "1.".into(), depth: 0, text: "**One** – first\ncontinued".into() },
                Block::ListItem { marker: "2.".into(), depth: 0, text: "Two".into() },
                Block::ListItem { marker: "•".into(), depth: 1, text: "inner".into() },
                Block::ListItem { marker: "☑".into(), depth: 0, text: "done".into() },
                Block::ListItem { marker: "☐".into(), depth: 0, text: "todo".into() },
            ]
        );
        assert_eq!(parse_blocks("-not a list"), vec![p("-not a list")]);
        assert_eq!(parse_blocks("2024. was a year"), vec![Block::ListItem { marker: "2024.".into(), depth: 0, text: "was a year".into() }]);
    }

    #[test]
    fn rules_quotes_tables() {
        assert_eq!(parse_blocks("a\n\n---\n\nb"), vec![p("a"), Block::Rule, p("b")]);
        assert_eq!(parse_blocks("* * *"), vec![Block::Rule]);
        assert_eq!(parse_blocks("> quoted\n> more\nafter"), vec![Block::Quote("quoted\nmore".into()), p("after")]);
        let b = parse_blocks("| Name | Qty | Note |\n|:-----|----:|:---:|\n| a \\| b | 1 | x |\n| c | 22 |\ntail");
        let rows: Vec<Vec<String>> =
            vec![vec!["Name".into(), "Qty".into(), "Note".into()], vec!["a | b".into(), "1".into(), "x".into()], vec!["c".into(), "22".into(), "".into()]];
        assert_eq!(b, vec![Block::Table { rows, align: vec![Align::Left, Align::Right, Align::Center] }, p("tail")]);
        // A pipe without a separator row is just text.
        assert_eq!(parse_blocks("a | b"), vec![p("a | b")]);
    }

    #[test]
    fn inline_sanitizing() {
        assert_eq!(sanitize_inline("use `a<b>` and <div>"), "use `a<b>` and \\<div>");
        assert_eq!(sanitize_inline("![alt](http://x/y.png)"), "[alt](http://x/y.png)");
        assert_eq!(sanitize_inline("note[^1] costs $5"), "note\\[^1] costs \\$5");
        assert_eq!(sanitize_inline("a ` b"), "a \\` b");
        assert_eq!(sanitize_inline("``code ` tick`` ok"), "``code ` tick`` ok");
        assert_eq!(sanitize_inline("**bold** _it_ [l](u)"), "**bold** _it_ [l](u)");
        assert_eq!(sanitize_inline("keep \\< escaped"), "keep \\< escaped");
    }

    #[test]
    fn inline_stripping() {
        assert_eq!(strip_inline("**Bold** and `code` and [link](http://x) snake_case _em_"), "Bold and code and link snake_case em");
    }

    #[test]
    fn table_as_text() {
        let rows = vec![vec!["Name".to_string(), "Qty".to_string()], vec!["apple".to_string(), "3".to_string()]];
        assert_eq!(table_text(&rows), "Name   Qty\n─────  ───\napple  3");
    }

    #[test]
    fn empty_and_whitespace() {
        assert!(parse_blocks("").is_empty());
        assert!(parse_blocks("\n\n  \n").is_empty());
    }
}
