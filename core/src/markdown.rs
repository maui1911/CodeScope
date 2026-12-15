//! The Markdown a bot writes in its messages, read for drawing: headings, lists, code, bold and
//! italics. Everything else stays as it was written. So does a link, stars and all, as the
//! address it leads to has to show: a bot also repeats text that strangers wrote.

use std::collections::HashMap;
use std::ops::Range;

/// How a stretch of text is set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Set {
    /// `**bold**`.
    pub strong: bool,
    /// `*italics*`.
    pub emphasis: bool,
    /// `` `code` ``.
    pub code: bool,
}

/// Text without its marks, with the stretches that are set apart, in order and apart from each
/// other; their ranges are in bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inline {
    /// What to show.
    pub text: String,
    /// The stretches that are not plain.
    pub spans: Vec<(Range<usize>, Set)>,
}

/// One block of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Plain lines; a line break in it is one the bot made.
    Paragraph(Inline),
    /// `# a heading`, of any level.
    Heading(Inline),
    /// One item of a list.
    Item {
        /// How deep it is nested, from 0.
        depth: usize,
        /// `•`, or the number it was given, such as `2.`.
        marker: String,
        /// Its text.
        text: Inline,
    },
    /// A fenced block, as it was written.
    Code(String),
    /// `---`.
    Rule,
}

/// The deepest an item is drawn.
const DEPTH_MAX: usize = 4;

/// Reads `source` as blocks, in order.
pub fn blocks(source: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut open: Option<Open> = None;
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some(fence) = fence(trimmed) {
            close(&mut open, &mut blocks);
            let mut code = Vec::new();
            for line in lines.by_ref() {
                let end = line.trim();
                if end.starts_with(fence) && end.chars().all(|c| fence.starts_with(c)) {
                    break;
                }
                code.push(line);
            }
            blocks.push(Block::Code(code.join("\n")));
        } else if trimmed.is_empty() {
            close(&mut open, &mut blocks);
        } else if is_rule(trimmed) {
            close(&mut open, &mut blocks);
            blocks.push(Block::Rule);
        } else if let Some(text) = heading(trimmed) {
            close(&mut open, &mut blocks);
            blocks.push(Block::Heading(inline(text)));
        } else if let Some((marker, text)) = item(trimmed) {
            close(&mut open, &mut blocks);
            let depth = (indent(line) / 2).min(DEPTH_MAX);
            open = Some(Open { item: Some((depth, marker)), text: text.to_string() });
        } else {
            // A plain line goes on with the paragraph or the item it follows.
            match &mut open {
                Some(open) => {
                    open.text.push('\n');
                    open.text.push_str(if open.item.is_some() { trimmed } else { line.trim_end() });
                }
                None => open = Some(Open { item: None, text: line.trim_end().to_string() }),
            }
        }
    }
    close(&mut open, &mut blocks);
    blocks
}

/// A block whose next line may still belong to it.
struct Open {
    item: Option<(usize, String)>,
    text: String,
}

fn close(open: &mut Option<Open>, blocks: &mut Vec<Block>) {
    let Some(Open { item, text }) = open.take() else { return };
    let text = inline(&text);
    blocks.push(match item {
        Some((depth, marker)) => Block::Item { depth, marker, text },
        None => Block::Paragraph(text),
    });
}

/// The fence a line opens a code block with.
fn fence(line: &str) -> Option<&'static str> {
    ["```", "~~~"]
        .into_iter()
        .find(|fence| line.strip_prefix(fence).is_some_and(|info| !info.contains('`')))
}

fn is_rule(line: &str) -> bool {
    line.len() >= 3 && ["-", "*", "_"].iter().any(|mark| line.replace(mark, "").is_empty())
}

fn heading(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let level = line.len() - text.len();
    ((1..=6).contains(&level) && text.starts_with(' ')).then(|| text.trim())
}

/// The marker and the text of a list item.
fn item(line: &str) -> Option<(String, &str)> {
    if let Some(text) = ["- ", "* ", "+ "].iter().find_map(|mark| line.strip_prefix(mark)) {
        return Some(("•".to_string(), text.trim_start()));
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &line[digits..];
    let text = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "))?;
    (1..=3).contains(&digits).then(|| (line[..=digits].to_string(), text.trim_start()))
}

fn indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// Reads the marks within a block's text. A mark without its other half stays in the text.
pub fn inline(source: &str) -> Inline {
    let pieces = pieces(source);
    let mut out = Inline::default();
    let all = 0..pieces.len();
    Reader { source, code: code_ends(&pieces), pieces }.read(all, Set::default(), &mut out);
    out
}

/// What a stretch of a block's text is, by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Text, an address among it.
    Plain,
    /// A backslash that has the mark after it meant as itself.
    Escape,
    /// A run of so many backticks. After a backslash one opens no code, and may still end it.
    Ticks { long: usize, escaped: bool },
    /// A run of so many stars.
    Stars(usize),
}

/// Cuts `source` into its marks and the text between them. An address is one piece: nothing in
/// it is a mark.
fn pieces(source: &str) -> Vec<(Range<usize>, Kind)> {
    let mut pieces: Vec<(Range<usize>, Kind)> = Vec::new();
    let mut at = 0;
    while let Some(c) = source[at..].chars().next() {
        let rest = &source[at..];
        let escaped = matches!(pieces.last(), Some((_, Kind::Escape)));
        let (long, kind) = match c {
            '\\' if !escaped && rest[1..].starts_with(['*', '`', '\\']) => (1, Kind::Escape),
            '`' => {
                let long = run(rest, '`');
                (long, Kind::Ticks { long, escaped })
            }
            '*' if !escaped => {
                let long = run(rest, '*');
                (long, Kind::Stars(long))
            }
            _ => (address(rest).unwrap_or(c.len_utf8()), Kind::Plain),
        };
        match pieces.last_mut() {
            Some((range, Kind::Plain)) if kind == Kind::Plain => range.end += long,
            _ => pieces.push((at..at + long, kind)),
        }
        at += long;
    }
    pieces
}

/// For each run of backticks, the next one as long, which ends the code it opens.
fn code_ends(pieces: &[(Range<usize>, Kind)]) -> Vec<Option<usize>> {
    let mut next = HashMap::new();
    let mut ends = vec![None; pieces.len()];
    for (index, (_, kind)) in pieces.iter().enumerate().rev() {
        if let Kind::Ticks { long, escaped } = kind {
            let end = next.insert(*long, index);
            ends[index] = end.filter(|_| !escaped);
        }
    }
    ends
}

/// How long the address is that `text` starts with, if it does: a link's, or one by itself,
/// without the marks and the stops that end the text around it.
fn address(text: &str) -> Option<usize> {
    if text.starts_with("](") {
        let mut open = 0;
        let end = text.char_indices().find(|(_, c)| {
            open += i32::from(*c == '(') - i32::from(*c == ')');
            c.is_whitespace() || (*c == ')' && open == 0)
        });
        return Some(end.map_or(text.len(), |(at, _)| at));
    }
    if !["https://", "http://"].iter().any(|scheme| text.starts_with(scheme)) {
        return None;
    }
    let whole = &text[..text.find(char::is_whitespace).unwrap_or(text.len())];
    Some(whole.trim_end_matches(['*', '`', ')', '.', ',', ';', ':', '!', '?']).len())
}

/// How many of `mark` the text starts with.
fn run(text: &str, mark: char) -> usize {
    text.chars().take_while(|c| *c == mark).count()
}

struct Reader<'a> {
    source: &'a str,
    pieces: Vec<(Range<usize>, Kind)>,
    /// Where the code ends that each piece opens.
    code: Vec<Option<usize>>,
}

impl Reader<'_> {
    /// Adds the pieces of `within`, set as `set` and as their marks say.
    fn read(&self, within: Range<usize>, set: Set, out: &mut Inline) {
        let end = within.end;
        let mut at = within.start;
        // Once a mark finds no other half, neither does a later one: looking again for each
        // would take a long text full of stars quadratic time.
        let (mut strong, mut emphasis) = (!set.strong, !set.emphasis);
        while at < end {
            let (range, kind) = &self.pieces[at];
            if let Some(close) = self.code[at].filter(|to| *to < end) {
                let code = &self.source[range.end..self.pieces[close].0.start];
                let inner = code.strip_prefix(' ').and_then(|code| code.strip_suffix(' '));
                let code = inner.filter(|inner| !inner.trim().is_empty()).unwrap_or(code);
                push(out, code, Set { code: true, ..set });
                at = close + 1;
                continue;
            }
            match *kind {
                Kind::Escape => {}
                Kind::Stars(long @ (1 | 2)) if self.opens(at) => {
                    let (wanted, inner) = match long {
                        1 => (&mut emphasis, Set { emphasis: true, ..set }),
                        _ => (&mut strong, Set { strong: true, ..set }),
                    };
                    let close = if *wanted { self.close(at + 1..end, long) } else { None };
                    match close {
                        Some(close) => {
                            self.read(at + 1..close, inner, out);
                            at = close;
                        }
                        None => {
                            *wanted = false;
                            push(out, &self.source[range.clone()], set);
                        }
                    }
                }
                _ => push(out, &self.source[range.clone()], set),
            }
            at += 1;
        }
    }

    /// Whether the stars at `at` can open: something follows them, and one star starts a word.
    fn opens(&self, at: usize) -> bool {
        let (range, kind) = &self.pieces[at];
        let before = self.source[..range.start].chars().next_back();
        let after = self.source[range.end..].chars().next();
        after.is_some_and(|c| !c.is_whitespace())
            && (*kind == Kind::Stars(2) || !before.is_some_and(char::is_alphanumeric))
    }

    /// Where what `long` stars open ends: the next run as long that follows a character and,
    /// for one star, ends a word. Stars in code end nothing.
    fn close(&self, within: Range<usize>, long: usize) -> Option<usize> {
        let mut at = within.start;
        while at < within.end {
            let (range, kind) = &self.pieces[at];
            let before = self.source[..range.start].chars().next_back();
            let after = self.source[range.end..].chars().next();
            if *kind == Kind::Stars(long)
                && before.is_some_and(|c| !c.is_whitespace())
                && (long == 2 || !after.is_some_and(char::is_alphanumeric))
            {
                return Some(at);
            }
            at = self.code[at].filter(|to| *to < within.end).unwrap_or(at) + 1;
        }
        None
    }
}

fn push(out: &mut Inline, text: &str, set: Set) {
    let start = out.text.len();
    out.text.push_str(text);
    let end = out.text.len();
    if set == Set::default() || start == end {
        return;
    }
    match out.spans.last_mut() {
        Some((range, last)) if *last == set && range.end == start => range.end = end,
        _ => out.spans.push((start..end, set)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with each stretch in the marks it is set with: `<b>`, `<i>` and `<c>`.
    fn shown(inline: &Inline) -> String {
        let mut out = String::new();
        let mut at = 0;
        for (range, set) in &inline.spans {
            assert!(range.start >= at && range.end > range.start, "{inline:?}");
            let marks: String = [(set.strong, 'b'), (set.emphasis, 'i'), (set.code, 'c')]
                .iter()
                .filter_map(|(on, mark)| on.then_some(*mark))
                .collect();
            out.push_str(&inline.text[at..range.start]);
            out.push_str(&format!("<{marks}:{}>", &inline.text[range.clone()]));
            at = range.end;
        }
        out + &inline.text[at..]
    }

    #[test]
    fn marks_set_their_text_apart_and_are_gone() {
        for (source, expected) in [
            ("**web-1** is up", "<b:web-1> is up"),
            ("run `docker ps -a` there", "run <c:docker ps -a> there"),
            ("*maybe* not", "<i:maybe> not"),
            ("**`api` is down**", "<bc:api><b: is down>"),
            ("**down *since* ten**", "<b:down ><bi:since><b: ten>"),
            ("a ``b ` c`` d", "a <c:b ` c> d"),
            ("`` `x` ``", "<c:`x`>"),
            ("`**x**`", "<c:**x**>"),
            (r"\*not\* it", "*not* it"),
            ("**één** – één", "<b:één> – één"),
            (r"*one \* two*", "<i:one * two>"),
            (r"**a\** b**", "<b:a** b>"),
            (r"in `C:\logs\`, *not* \`here\`", "in <c:C:\\logs\\>, <i:not> `here`"),
            (r"a \\ b", "a \\ b"),
            ("**https://example.com**, so", "<b:https://example.com>, so"),
            ("**[a](https://example.com/)**", "<b:[a](https://example.com/)>"),
            ("**see https://example.com/a**b/ now**", "<b:see https://example.com/a**b/ now>"),
        ] {
            assert_eq!(shown(&inline(source)), expected, "{source}");
        }
    }

    #[test]
    fn what_is_no_mark_stays_as_it_was_written() {
        for source in [
            "2 * 3 * 4",
            "*.log and *.txt",
            "a*b*c",
            "**no end",
            "`no end",
            "****",
            "** x **",
            "bot_reader_key",
            r"C:\temp\new",
            "[here](https://example.com/a)",
            "[logs](https://example.com/**private**/index)",
            "[logs](/a/`b`/*c*/d)",
            "[logs](https://example.com/a(b)/**private**/index) **",
            "a ` typo [logs](/a/`b`/c)",
            "https://example.com/*a*/`b`/c and on",
            "",
        ] {
            assert_eq!(shown(&inline(source)), source);
        }
    }

    #[test]
    fn a_message_reads_as_its_blocks() {
        let source = "# Two containers\n\nAll *up*:\n- **web** – 3 weeks\n  port 443\n  - nested\n\
                      2) second\n\n```sh\n# no heading\n- no item\n```\n---\nDone.\nBye.";
        let plain = |text: &str| Inline { text: text.into(), spans: Vec::new() };
        let item = |depth, marker: &str, text: Inline| Block::Item {
            depth,
            marker: marker.into(),
            text,
        };
        assert_eq!(
            blocks(source),
            [
                Block::Heading(plain("Two containers")),
                Block::Paragraph(inline("All *up*:")),
                item(0, "•", inline("**web** – 3 weeks\nport 443")),
                item(1, "•", plain("nested")),
                item(0, "2)", plain("second")),
                Block::Code("# no heading\n- no item".into()),
                Block::Rule,
                Block::Paragraph(plain("Done.\nBye.")),
            ]
        );
    }

    #[test]
    fn a_line_that_only_looks_like_a_block_is_text() {
        for source in ["#5 is open", "-1 degrees", "2026. That year", "1.5 GB", "--", "```x``` y"] {
            let blocks = blocks(source);
            assert!(matches!(blocks.as_slice(), [Block::Paragraph(_)]), "{source}: {blocks:?}");
        }
        assert_eq!(blocks("```\nnever closed"), [Block::Code("never closed".into())]);
        assert!(blocks(" \n\n").is_empty());
    }

    #[test]
    fn every_short_row_of_marks_keeps_its_letters_and_its_spans_within_them() {
        let parts = ["*", "**", "`", "\\", " ", "é", "](", ")", "https://", "\n- "];
        let count = parts.len();
        for number in 0..count.pow(5) {
            let row: String = (0..5).map(|at| parts[number / count.pow(at) % count]).collect();
            let read = inline(&row);
            shown(&read);
            assert_eq!(read.text.matches('é').count(), row.matches('é').count(), "{row:?}");
            assert_eq!(read.text.matches("://").count(), row.matches("://").count(), "{row:?}");
            blocks(&row);
        }
    }

    #[test]
    fn a_long_text_of_marks_reads_at_once() {
        let marks = [
            "\\``x", "](", "https://", "\\", "*h", "*", "**a ", " *a", "`",
            "``a`", "**`", "*a**b", "\\*", "**a** ",
        ];
        for mark in marks {
            let long = format!("*a{}*", mark.repeat(60_000 / mark.len()));
            let started = std::time::Instant::now();
            blocks(&long);
            let took = started.elapsed();
            assert!(took.as_millis() < 500, "{mark:?} took {took:?}");
        }
    }
}
