use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Flat arena-indexed Markdown AST produced by [`parse_markdown`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdDocument {
    pub blocks: Vec<MdBlock>,
    pub root: Vec<u32>,
}

/// A block-level Markdown node stored inside [`MdDocument::blocks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Heading {
        level: u8,
        runs: Vec<MdRun>,
    },
    Paragraph {
        runs: Vec<MdRun>,
    },
    Image {
        alt: String,
        src: String,
    },
    CodeBlock {
        lang: Option<String>,
        code: String,
    },
    BlockQuote {
        children: Vec<u32>,
    },
    List {
        ordered: bool,
        start: u64,
        items: Vec<MdListItem>,
    },
    Table {
        alignments: Vec<MdAlign>,
        headers: Vec<MdTableCell>,
        rows: Vec<Vec<MdTableCell>>,
    },
    ThematicBreak,
}

/// An item inside [`MdBlock::List`], optionally carrying a GFM task-list checkbox state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdListItem {
    pub checked: Option<bool>,
    pub children: Vec<u32>,
}

/// A single cell in a GFM [`MdBlock::Table`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdTableCell {
    pub runs: Vec<MdRun>,
}

/// Column text alignment for a GFM [`MdBlock::Table`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MdAlign {
    None,
    Left,
    Center,
    Right,
}

/// Classification of a validated Markdown link or image destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MdLinkKind {
    #[default]
    None,
    External,
    LocalFile,
}

/// Parsed local file link destination with optional 1-based line anchor range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLinkTarget {
    pub raw_path: String,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

/// A styled inline text span with optional sanitized hyperlink target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdRun {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub link: Option<String>,
    pub link_kind: MdLinkKind,
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Validates a `file://` URI against local-only rules:
/// - `file:///` (empty host) or `file://localhost/` (case-insensitive)
/// - non-empty path after the leading `/`
/// - no raw or percent-encoded ASCII control characters
/// - rejects UNC / remote-host evasions (`file://evil.com/...`, `file:////...`,
///   `file:///\...`, `file:///%2F...`, `file:///%5C%5C...`)
pub(crate) fn is_safe_local_file_uri(uri: &str) -> bool {
    if uri.is_empty() || uri.chars().any(char::is_control) {
        return false;
    }
    if !starts_with_ignore_ascii_case(uri, "file://") {
        return false;
    }
    let rest = &uri[7..];
    let without_frag = rest.split('#').next().unwrap_or(rest);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let Some(slash_idx) = without_query.find('/') else {
        return false;
    };
    let authority = &without_query[..slash_idx];
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return false;
    }
    let path_part = &without_query[slash_idx..];
    if path_part.len() <= 1 {
        return false;
    }
    let after_slash = &path_part[1..];
    let first_decoded = if after_slash.starts_with('%') {
        let bytes = after_slash.as_bytes();
        if bytes.len() < 3 {
            return false;
        }
        let (Some(hi), Some(lo)) = (hex_val(bytes[1]), hex_val(bytes[2])) else {
            return false;
        };
        (hi << 4) | lo
    } else {
        after_slash.as_bytes()[0]
    };
    if first_decoded == b'/' || first_decoded == b'\\' {
        return false;
    }
    let bytes = path_part.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return false;
            }
            let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) else {
                return false;
            };
            let decoded = (hi << 4) | lo;
            if decoded <= 0x1f || decoded == 0x7f {
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    true
}

fn is_windows_abs_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// Classifies a Markdown link or image destination into [`MdLinkKind::External`],
/// [`MdLinkKind::LocalFile`], or `None` when empty, unsafe, or a pure fragment.
pub fn classify_link(raw: &str) -> Option<(MdLinkKind, String)> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    for scheme in ["https://", "http://", "mailto:"] {
        if starts_with_ignore_ascii_case(trimmed, scheme) {
            return (trimmed.len() > scheme.len())
                .then(|| (MdLinkKind::External, trimmed.to_string()));
        }
    }

    if starts_with_ignore_ascii_case(trimmed, "file://") {
        return is_safe_local_file_uri(trimmed)
            .then(|| (MdLinkKind::LocalFile, trimmed.to_string()));
    }

    if trimmed.starts_with('#') || trimmed.starts_with('?') {
        return None;
    }

    if trimmed.starts_with("//") || trimmed.starts_with('\\') || trimmed.starts_with(r"/\") {
        return None;
    }

    if trimmed.starts_with('/') || is_windows_abs_path(trimmed) {
        return Some((MdLinkKind::LocalFile, trimmed.to_string()));
    }

    let first_delim = trimmed.find(['/', '?', '#']).unwrap_or(trimmed.len());
    if trimmed[..first_delim].contains(':') {
        return None;
    }

    Some((MdLinkKind::LocalFile, trimmed.to_string()))
}

/// Validates a link destination against the external URI scheme whitelist
/// (`http://`, `https://`, `mailto:`, case-insensitive) and rejects empty
/// strings, local file links, or strings containing control characters.
pub fn sanitize_link_url(raw: &str) -> Option<String> {
    match classify_link(raw) {
        Some((MdLinkKind::External, url)) => Some(url),
        _ => None,
    }
}

fn parse_positive_line(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = s.parse().ok()?;
    (n >= 1).then_some(n)
}

fn parse_non_neg_u32(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_hash_line_anchor(s: &str) -> Option<(&str, u32, Option<u32>)> {
    let hash_idx = s.rfind('#')?;
    if hash_idx == 0 {
        return None;
    }
    let path_part = &s[..hash_idx];
    let frag = &s[hash_idx + 1..];
    let rest = frag.strip_prefix('L')?;
    if rest.is_empty() {
        return None;
    }
    if let Some((start_str, end_raw)) = rest.split_once('-') {
        let end_str = end_raw.strip_prefix('L').unwrap_or(end_raw);
        let start = parse_positive_line(start_str)?;
        let end = parse_positive_line(end_str)?;
        if end < start {
            return None;
        }
        Some((path_part, start, Some(end)))
    } else {
        let start = parse_positive_line(rest)?;
        Some((path_part, start, None))
    }
}

fn parse_colon_line_anchor(s: &str) -> Option<(&str, u32, Option<u32>)> {
    let sep_end = s.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let segment = &s[sep_end..];
    if segment.contains('#') || segment.contains('?') {
        return None;
    }
    if sep_end == 0 {
        let bytes = segment.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return None;
        }
    }

    let last_colon = segment.rfind(':')?;
    if last_colon == 0 {
        return None;
    }
    let before_last = &segment[..last_colon];
    let after_last = &segment[last_colon + 1..];

    // Check `<file>:<line>:<col>` first so `:0:8` rejects cleanly without falling through.
    if !after_last.is_empty()
        && after_last.bytes().all(|b| b.is_ascii_digit())
        && let Some(prev_colon) = before_last.rfind(':')
    {
        let line_str = &before_last[prev_colon + 1..];
        if !line_str.is_empty() && line_str.bytes().all(|b| b.is_ascii_digit()) {
            if prev_colon == 0 {
                return None;
            }
            let line = parse_positive_line(line_str)?;
            let _col = parse_non_neg_u32(after_last)?;
            let cut = sep_end + prev_colon;
            return Some((&s[..cut], line, None));
        }
    }

    // Check `<file>:<start>-<end>`.
    if let Some((start_str, end_str)) = after_last.split_once('-') {
        if !start_str.is_empty()
            && start_str.bytes().all(|b| b.is_ascii_digit())
            && !end_str.is_empty()
            && end_str.bytes().all(|b| b.is_ascii_digit())
        {
            if let Some(prev_colon) = before_last.rfind(':') {
                let prev_tail = &before_last[prev_colon + 1..];
                if !prev_tail.is_empty() && prev_tail.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
            }
            let start = parse_positive_line(start_str)?;
            let end = parse_positive_line(end_str)?;
            if end < start {
                return None;
            }
            let cut = sep_end + last_colon;
            return Some((&s[..cut], start, Some(end)));
        }
        return None;
    }

    // Check `<file>:<line>`.
    let line = parse_positive_line(after_last)?;
    let cut = sep_end + last_colon;
    Some((&s[..cut], line, None))
}

/// Extracts an optional trailing 1-based line anchor (`#L42`, `#L10-L25`, `#L10-25`,
/// `:42`, `:42:8`, `:10-20`) from a local file link target while preserving Windows
/// drive colons and `#` characters inside directory/file names.
///
/// 0-based line numbers, reversed ranges (`end < start`), and overflowing values are
/// rejected cleanly by returning the target unmodified with `line_start = None, line_end = None`.
pub fn parse_file_link_target(raw: &str) -> FileLinkTarget {
    let trimmed = raw.trim();
    if let Some((path, start, end)) =
        parse_hash_line_anchor(trimmed).or_else(|| parse_colon_line_anchor(trimmed))
    {
        return FileLinkTarget {
            raw_path: path.to_string(),
            line_start: Some(start),
            line_end: end,
        };
    }
    FileLinkTarget {
        raw_path: trimmed.to_string(),
        line_start: None,
        line_end: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strikethrough: bool,
}

struct PendingImage {
    alt: String,
    target: Option<(MdLinkKind, String)>,
}

struct PendingText {
    buf: String,
    style: InlineStyle,
}

#[derive(Default)]
enum StandaloneImageState {
    #[default]
    Empty,
    SingleLocalImage {
        alt: String,
        src: String,
    },
    Disqualified,
}

#[derive(Default)]
struct ParagraphBuf {
    runs: Vec<MdRun>,
    standalone_image: StandaloneImageState,
}

impl ParagraphBuf {
    fn is_empty(&self) -> bool {
        self.runs.is_empty() && matches!(self.standalone_image, StandaloneImageState::Empty)
    }

    fn push_run(&mut self, run: MdRun) {
        if run.text.is_empty() {
            return;
        }
        if run.code || run.link.is_some() || !run.text.trim().is_empty() {
            self.standalone_image = StandaloneImageState::Disqualified;
        }
        push_merged_run(&mut self.runs, run);
    }

    fn push_local_image(&mut self, alt: String, src: String, style: InlineStyle) {
        self.standalone_image = match self.standalone_image {
            StandaloneImageState::Empty => StandaloneImageState::SingleLocalImage {
                alt: alt.clone(),
                src: src.clone(),
            },
            StandaloneImageState::SingleLocalImage { .. } | StandaloneImageState::Disqualified => {
                StandaloneImageState::Disqualified
            }
        };
        let rendered_alt = if alt.is_empty() {
            format!("[{src}]")
        } else {
            format!("[{alt}]")
        };
        push_merged_run(
            &mut self.runs,
            MdRun {
                text: rendered_alt,
                bold: style.bold,
                italic: style.italic,
                strikethrough: style.strikethrough,
                code: false,
                link: Some(src),
                link_kind: MdLinkKind::LocalFile,
            },
        );
    }

    fn into_block(self) -> MdBlock {
        match self.standalone_image {
            StandaloneImageState::SingleLocalImage { alt, src } => MdBlock::Image { alt, src },
            StandaloneImageState::Empty | StandaloneImageState::Disqualified => {
                MdBlock::Paragraph { runs: self.runs }
            }
        }
    }
}

enum Container {
    Root {
        children: Vec<u32>,
        pending: ParagraphBuf,
    },
    BlockQuote {
        children: Vec<u32>,
        pending: ParagraphBuf,
    },
    List {
        ordered: bool,
        start: u64,
        items: Vec<MdListItem>,
    },
    ListItem {
        checked: Option<bool>,
        children: Vec<u32>,
        pending: ParagraphBuf,
    },
    Heading {
        level: u8,
        runs: Vec<MdRun>,
    },
    Paragraph {
        buf: ParagraphBuf,
    },
    HtmlBlock {
        text: String,
    },
    CodeBlock {
        lang: Option<String>,
        code: String,
    },
    Table {
        alignments: Vec<MdAlign>,
        headers: Vec<MdTableCell>,
        rows: Vec<Vec<MdTableCell>>,
    },
    TableHead {
        cells: Vec<MdTableCell>,
    },
    TableRow {
        cells: Vec<MdTableCell>,
    },
    TableCell {
        runs: Vec<MdRun>,
    },
}

struct ParseState {
    blocks: Vec<MdBlock>,
    stack: Vec<Container>,
    bold_depth: usize,
    italic_depth: usize,
    strike_depth: usize,
    link_stack: Vec<Option<(MdLinkKind, String)>>,
    image_stack: Vec<PendingImage>,
    pending_text: Option<PendingText>,
}

impl ParseState {
    fn new() -> Self {
        Self {
            blocks: Vec::new(),
            stack: vec![Container::Root {
                children: Vec::new(),
                pending: ParagraphBuf::default(),
            }],
            bold_depth: 0,
            italic_depth: 0,
            strike_depth: 0,
            link_stack: Vec::new(),
            image_stack: Vec::new(),
            pending_text: None,
        }
    }

    fn current_style(&self) -> InlineStyle {
        InlineStyle {
            bold: self.bold_depth > 0,
            italic: self.italic_depth > 0,
            strikethrough: self.strike_depth > 0,
        }
    }

    fn current_link(&self) -> (Option<String>, MdLinkKind) {
        match self.link_stack.last().and_then(Clone::clone) {
            Some((kind, url)) => (Some(url), kind),
            None => (None, MdLinkKind::None),
        }
    }

    fn push_styled_run(&mut self, text: String, code: bool) {
        let style = self.current_style();
        let (link, link_kind) = self.current_link();
        push_run_to_top(
            &mut self.stack,
            MdRun {
                text,
                bold: style.bold,
                italic: style.italic,
                strikethrough: style.strikethrough,
                code,
                link,
                link_kind,
            },
        );
    }

    fn flush_pending_text(&mut self) {
        if let Some(pt) = self.pending_text.take() {
            push_text_with_bare_urls(&mut self.stack, &pt.buf, pt.style);
        }
    }

    fn flush_pending_runs(&mut self) {
        flush_pending_runs(&mut self.stack, &mut self.blocks);
    }

    fn attach_block(&mut self, block: MdBlock) {
        attach_block(&mut self.stack, &mut self.blocks, block);
    }

    fn handle_event(&mut self, event: Event<'_>) {
        // Coalesce consecutive Event::Text nodes with identical style so bare URLs
        // split by pulldown-cmark at `_` or entities stay intact before scanning.
        if !matches!(event, Event::Text(_)) {
            self.flush_pending_text();
        }
        match event {
            Event::Start(tag) => self.handle_start(tag),
            Event::End(tag_end) => self.handle_end(tag_end),
            Event::Text(text) => self.handle_text(text.into_string()),
            Event::Code(code_text) => {
                if let Some(img) = self.image_stack.last_mut() {
                    img.alt.push_str(code_text.as_ref());
                } else {
                    self.push_styled_run(code_text.into_string(), true);
                }
            }
            Event::Html(html) => {
                if let Some(img) = self.image_stack.last_mut() {
                    img.alt.push_str(html.as_ref());
                } else if let Some(Container::HtmlBlock { text }) = self.stack.last_mut() {
                    text.push_str(html.as_ref());
                } else {
                    self.push_styled_run(html.into_string(), false);
                }
            }
            Event::InlineHtml(html) => {
                if let Some(img) = self.image_stack.last_mut() {
                    img.alt.push_str(html.as_ref());
                } else {
                    self.push_styled_run(html.into_string(), false);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(img) = self.image_stack.last_mut() {
                    img.alt.push(' ');
                } else if let Some(Container::CodeBlock { code, .. }) = self.stack.last_mut() {
                    code.push('\n');
                } else {
                    self.push_styled_run("\n".to_string(), false);
                }
            }
            Event::Rule => {
                self.flush_pending_runs();
                self.attach_block(MdBlock::ThematicBreak);
            }
            Event::TaskListMarker(checked) => {
                for container in self.stack.iter_mut().rev() {
                    if let Container::ListItem {
                        checked: item_checked,
                        ..
                    } = container
                    {
                        *item_checked = Some(checked);
                        break;
                    }
                }
            }
            Event::InlineMath(s) | Event::DisplayMath(s) | Event::FootnoteReference(s) => {
                if let Some(img) = self.image_stack.last_mut() {
                    img.alt.push_str(s.as_ref());
                } else {
                    self.push_styled_run(s.into_string(), false);
                }
            }
        }
    }

    fn handle_text(&mut self, text: String) {
        if !self.image_stack.is_empty() {
            self.flush_pending_text();
            if let Some(img) = self.image_stack.last_mut() {
                img.alt.push_str(&text);
            }
            return;
        }
        if matches!(self.stack.last(), Some(Container::CodeBlock { .. })) {
            self.flush_pending_text();
            if let Some(Container::CodeBlock { code, .. }) = self.stack.last_mut() {
                code.push_str(&text);
            }
            return;
        }
        if !self.link_stack.is_empty() {
            self.flush_pending_text();
            self.push_styled_run(text, false);
            return;
        }
        let style = self.current_style();
        match &mut self.pending_text {
            Some(pt) if pt.style == style => pt.buf.push_str(&text),
            _ => {
                self.flush_pending_text();
                self.pending_text = Some(PendingText { buf: text, style });
            }
        }
    }

    fn handle_start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                self.flush_pending_runs();
                self.stack.push(Container::Paragraph {
                    buf: ParagraphBuf::default(),
                });
            }
            Tag::Heading { level, .. } => {
                self.flush_pending_runs();
                self.stack.push(Container::Heading {
                    level: heading_level_to_u8(level),
                    runs: Vec::new(),
                });
            }
            Tag::BlockQuote(_) => {
                self.flush_pending_runs();
                self.stack.push(Container::BlockQuote {
                    children: Vec::new(),
                    pending: ParagraphBuf::default(),
                });
            }
            Tag::CodeBlock(kind) => {
                self.flush_pending_runs();
                let lang = match kind {
                    CodeBlockKind::Indented => None,
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                };
                self.stack.push(Container::CodeBlock {
                    lang,
                    code: String::new(),
                });
            }
            Tag::HtmlBlock => {
                self.flush_pending_runs();
                self.stack.push(Container::HtmlBlock {
                    text: String::new(),
                });
            }
            Tag::List(start) => {
                self.flush_pending_runs();
                self.stack.push(Container::List {
                    ordered: start.is_some(),
                    start: start.unwrap_or(1),
                    items: Vec::new(),
                });
            }
            Tag::Item => {
                self.stack.push(Container::ListItem {
                    checked: None,
                    children: Vec::new(),
                    pending: ParagraphBuf::default(),
                });
            }
            Tag::Table(alignments) => {
                self.flush_pending_runs();
                self.stack.push(Container::Table {
                    alignments: alignments.into_iter().map(map_alignment).collect(),
                    headers: Vec::new(),
                    rows: Vec::new(),
                });
            }
            Tag::TableHead => {
                self.stack.push(Container::TableHead { cells: Vec::new() });
            }
            Tag::TableRow => {
                self.stack.push(Container::TableRow { cells: Vec::new() });
            }
            Tag::TableCell => {
                self.stack.push(Container::TableCell { runs: Vec::new() });
            }
            Tag::Emphasis => self.italic_depth += 1,
            Tag::Strong => self.bold_depth += 1,
            Tag::Strikethrough => self.strike_depth += 1,
            Tag::Link { dest_url, .. } => {
                self.link_stack.push(classify_link(dest_url.as_ref()));
            }
            Tag::Image { dest_url, .. } => {
                self.image_stack.push(PendingImage {
                    alt: String::new(),
                    target: classify_link(dest_url.as_ref()),
                });
            }
            Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn handle_end(&mut self, tag_end: TagEnd) {
        match tag_end {
            TagEnd::Paragraph => {
                if let Some(Container::Paragraph { buf }) = self.stack.pop() {
                    self.attach_block(buf.into_block());
                }
            }
            TagEnd::Heading(_) => {
                if let Some(Container::Heading { level, runs }) = self.stack.pop() {
                    self.attach_block(MdBlock::Heading { level, runs });
                }
            }
            TagEnd::BlockQuote(_) => {
                if let Some(Container::BlockQuote {
                    mut children,
                    mut pending,
                }) = self.stack.pop()
                {
                    push_pending_paragraph(&mut self.blocks, &mut children, &mut pending);
                    self.attach_block(MdBlock::BlockQuote { children });
                }
            }
            TagEnd::CodeBlock => {
                if let Some(Container::CodeBlock { lang, mut code }) = self.stack.pop() {
                    strip_one_trailing_newline(&mut code);
                    self.attach_block(MdBlock::CodeBlock { lang, code });
                }
            }
            TagEnd::HtmlBlock => {
                if let Some(Container::HtmlBlock { mut text }) = self.stack.pop() {
                    strip_one_trailing_newline(&mut text);
                    if !text.is_empty() {
                        self.attach_block(MdBlock::Paragraph {
                            runs: vec![MdRun {
                                text,
                                bold: false,
                                italic: false,
                                strikethrough: false,
                                code: false,
                                link: None,
                                link_kind: MdLinkKind::None,
                            }],
                        });
                    }
                }
            }
            TagEnd::List(_) => {
                if let Some(Container::List {
                    ordered,
                    start,
                    items,
                }) = self.stack.pop()
                {
                    self.attach_block(MdBlock::List {
                        ordered,
                        start,
                        items,
                    });
                }
            }
            TagEnd::Item => {
                if let Some(Container::ListItem {
                    checked,
                    mut children,
                    mut pending,
                }) = self.stack.pop()
                {
                    push_pending_paragraph(&mut self.blocks, &mut children, &mut pending);
                    if let Some(Container::List { items, .. }) = self.stack.last_mut() {
                        items.push(MdListItem { checked, children });
                    }
                }
            }
            TagEnd::Table => {
                if let Some(Container::Table {
                    alignments,
                    headers,
                    rows,
                }) = self.stack.pop()
                {
                    self.attach_block(MdBlock::Table {
                        alignments,
                        headers,
                        rows,
                    });
                }
            }
            TagEnd::TableHead => {
                if let Some(Container::TableHead { cells }) = self.stack.pop()
                    && let Some(Container::Table { headers, .. }) = self.stack.last_mut()
                {
                    *headers = cells;
                }
            }
            TagEnd::TableRow => {
                if let Some(Container::TableRow { cells }) = self.stack.pop()
                    && let Some(Container::Table { rows, .. }) = self.stack.last_mut()
                {
                    rows.push(cells);
                }
            }
            TagEnd::TableCell => {
                if let Some(Container::TableCell { runs }) = self.stack.pop() {
                    match self.stack.last_mut() {
                        Some(Container::TableHead { cells })
                        | Some(Container::TableRow { cells }) => {
                            cells.push(MdTableCell { runs });
                        }
                        _ => {}
                    }
                }
            }
            TagEnd::Emphasis => self.italic_depth = self.italic_depth.saturating_sub(1),
            TagEnd::Strong => self.bold_depth = self.bold_depth.saturating_sub(1),
            TagEnd::Strikethrough => self.strike_depth = self.strike_depth.saturating_sub(1),
            TagEnd::Link => {
                self.link_stack.pop();
            }
            TagEnd::Image => {
                if let Some(img) = self.image_stack.pop() {
                    let img_url = img.target.as_ref().map(|(_, url)| url.as_str());
                    let rendered_alt = if img.alt.is_empty() {
                        format!("[{}]", img_url.unwrap_or("image"))
                    } else {
                        format!("[{}]", img.alt)
                    };
                    if let Some(outer) = self.image_stack.last_mut() {
                        outer.alt.push_str(&rendered_alt);
                    } else if self.link_stack.is_empty()
                        && let Some((MdLinkKind::LocalFile, src)) = img.target
                    {
                        let style = self.current_style();
                        push_local_image_to_top(&mut self.stack, img.alt, src, style);
                    } else {
                        let effective = match self.link_stack.last() {
                            Some(outer) => outer.clone(),
                            None => img.target,
                        };
                        let (link, link_kind) = match effective {
                            Some((kind, url)) => (Some(url), kind),
                            None => (None, MdLinkKind::None),
                        };
                        let style = self.current_style();
                        push_run_to_top(
                            &mut self.stack,
                            MdRun {
                                text: rendered_alt,
                                bold: style.bold,
                                italic: style.italic,
                                strikethrough: style.strikethrough,
                                code: false,
                                link,
                                link_kind,
                            },
                        );
                    }
                }
            }
            TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn finish(mut self) -> MdDocument {
        self.flush_pending_text();
        self.flush_pending_runs();
        let root = match self.stack.pop() {
            Some(Container::Root { children, .. }) => children,
            _ => Vec::new(),
        };
        MdDocument {
            blocks: self.blocks,
            root,
        }
    }
}

/// Parses CommonMark + GFM (tables, strikethrough, task lists) into a flat
/// arena [`MdDocument`] with sanitized links, literal raw HTML, and bare URL autolinking.
pub fn parse_markdown(input: &str) -> MdDocument {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut state = ParseState::new();
    for event in Parser::new_ext(input, options) {
        state.handle_event(event);
    }
    state.finish()
}

fn heading_level_to_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn map_alignment(align: Alignment) -> MdAlign {
    match align {
        Alignment::None => MdAlign::None,
        Alignment::Left => MdAlign::Left,
        Alignment::Center => MdAlign::Center,
        Alignment::Right => MdAlign::Right,
    }
}

fn strip_one_trailing_newline(s: &mut String) {
    if s.ends_with('\n') {
        s.pop();
        if s.ends_with('\r') {
            s.pop();
        }
    }
}

fn alloc_block(blocks: &mut Vec<MdBlock>, block: MdBlock) -> u32 {
    let idx = u32::try_from(blocks.len()).expect("markdown block count exceeds u32::MAX");
    blocks.push(block);
    idx
}

fn push_pending_paragraph(
    blocks: &mut Vec<MdBlock>,
    children: &mut Vec<u32>,
    pending: &mut ParagraphBuf,
) {
    if !pending.is_empty() {
        let buf = std::mem::take(pending);
        let idx = alloc_block(blocks, buf.into_block());
        children.push(idx);
    }
}

fn flush_pending_runs(stack: &mut [Container], blocks: &mut Vec<MdBlock>) {
    let Some(top) = stack.last_mut() else {
        return;
    };
    let (children, pending) = match top {
        Container::Root { children, pending }
        | Container::BlockQuote { children, pending }
        | Container::ListItem {
            children, pending, ..
        } => (children, pending),
        _ => return,
    };

    push_pending_paragraph(blocks, children, pending);
}

fn attach_block(stack: &mut [Container], blocks: &mut Vec<MdBlock>, block: MdBlock) {
    let idx = alloc_block(blocks, block);
    if let Some(
        Container::Root { children, .. }
        | Container::BlockQuote { children, .. }
        | Container::ListItem { children, .. },
    ) = stack.last_mut()
    {
        children.push(idx);
    }
}

fn push_merged_run(runs: &mut Vec<MdRun>, run: MdRun) {
    if run.text.is_empty() {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.bold == run.bold
        && last.italic == run.italic
        && last.strikethrough == run.strikethrough
        && last.code == run.code
        && last.link == run.link
        && last.link_kind == run.link_kind
    {
        last.text.push_str(&run.text);
        return;
    }
    runs.push(run);
}

fn push_run_to_top(stack: &mut [Container], run: MdRun) {
    if run.text.is_empty() {
        return;
    }
    match stack.last_mut() {
        Some(Container::Heading { runs, .. } | Container::TableCell { runs }) => {
            push_merged_run(runs, run);
        }
        Some(
            Container::Paragraph { buf }
            | Container::Root { pending: buf, .. }
            | Container::BlockQuote { pending: buf, .. }
            | Container::ListItem { pending: buf, .. },
        ) => {
            buf.push_run(run);
        }
        _ => {}
    }
}

fn push_local_image_to_top(
    stack: &mut [Container],
    alt: String,
    src: String,
    style: InlineStyle,
) {
    match stack.last_mut() {
        Some(
            Container::Paragraph { buf }
            | Container::Root { pending: buf, .. }
            | Container::BlockQuote { pending: buf, .. }
            | Container::ListItem { pending: buf, .. },
        ) => {
            buf.push_local_image(alt, src, style);
        }
        Some(Container::Heading { runs, .. } | Container::TableCell { runs }) => {
            let rendered_alt = if alt.is_empty() {
                format!("[{src}]")
            } else {
                format!("[{alt}]")
            };
            push_merged_run(
                runs,
                MdRun {
                    text: rendered_alt,
                    bold: style.bold,
                    italic: style.italic,
                    strikethrough: style.strikethrough,
                    code: false,
                    link: Some(src),
                    link_kind: MdLinkKind::LocalFile,
                },
            );
        }
        _ => {}
    }
}

/// Splits standalone `http://` and `https://` URLs out of plain text runs while
/// checking the left boundary (so `foohttps://` is not split) and trimming
/// trailing punctuation and unbalanced closing brackets (`.,;:!?)]}`).
fn push_text_with_bare_urls(stack: &mut [Container], text: &str, style: InlineStyle) {
    let mut cursor = 0;
    let mut idx = 0;

    while idx < text.len() {
        let rest = &text[idx..];
        let scheme_len = if starts_with_ignore_ascii_case(rest, "https://") {
            Some(8)
        } else if starts_with_ignore_ascii_case(rest, "http://") {
            Some(7)
        } else {
            None
        };

        if let Some(scheme_len) = scheme_len {
            let prev_char = text[..idx].chars().next_back();
            let left_ok = prev_char
                .is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '/' | '\\'));
            if left_ok {
                let raw_end = idx + find_url_candidate_end(rest);
                let trimmed_len = trim_url_end(&text[idx..raw_end]);
                if trimmed_len > scheme_len
                    && let Some(sanitized) = sanitize_link_url(&text[idx..idx + trimmed_len])
                {
                    if idx > cursor {
                        push_run_to_top(
                            stack,
                            MdRun {
                                text: text[cursor..idx].to_string(),
                                bold: style.bold,
                                italic: style.italic,
                                strikethrough: style.strikethrough,
                                code: false,
                                link: None,
                                link_kind: MdLinkKind::None,
                            },
                        );
                    }
                    let url_end = idx + trimmed_len;
                    push_run_to_top(
                        stack,
                        MdRun {
                            text: text[idx..url_end].to_string(),
                            bold: style.bold,
                            italic: style.italic,
                            strikethrough: style.strikethrough,
                            code: false,
                            link: Some(sanitized),
                            link_kind: MdLinkKind::External,
                        },
                    );
                    cursor = url_end;
                    idx = url_end;
                    continue;
                }
            }
        }

        let ch_len = rest.chars().next().map_or(1, char::len_utf8);
        idx += ch_len;
    }

    if cursor < text.len() {
        push_run_to_top(
            stack,
            MdRun {
                text: text[cursor..].to_string(),
                bold: style.bold,
                italic: style.italic,
                strikethrough: style.strikethrough,
                code: false,
                link: None,
                link_kind: MdLinkKind::None,
            },
        );
    }
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|slice| slice.eq_ignore_ascii_case(prefix))
}

fn find_url_candidate_end(rest: &str) -> usize {
    for (byte_idx, ch) in rest.char_indices() {
        if ch.is_whitespace()
            || ch.is_control()
            || matches!(
                ch,
                '<' | '>'
                    | '"'
                    | '\''
                    | '`'
                    | '，'
                    | '。'
                    | '；'
                    | '：'
                    | '！'
                    | '？'
                    | '）'
                    | '】'
                    | '」'
                    | '、'
                    | '》'
            )
        {
            return byte_idx;
        }
    }
    rest.len()
}

fn trim_url_end(candidate: &str) -> usize {
    let mut end = candidate.len();
    loop {
        let slice = &candidate[..end];
        let Some(ch) = slice.chars().next_back() else {
            break;
        };
        let strip = match ch {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => count_char(slice, ')') > count_char(slice, '('),
            ']' => count_char(slice, ']') > count_char(slice, '['),
            '}' => count_char(slice, '}') > count_char(slice, '{'),
            _ => false,
        };
        if strip {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn count_char(s: &str, target: char) -> usize {
    s.chars().filter(|&c| c == target).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain_run(text: &str) -> MdRun {
        MdRun {
            text: text.to_string(),
            bold: false,
            italic: false,
            strikethrough: false,
            code: false,
            link: None,
            link_kind: MdLinkKind::None,
        }
    }

    fn concat_runs(runs: &[MdRun]) -> String {
        runs.iter().map(|r| r.text.as_str()).collect()
    }

    #[test]
    fn parses_headings_paragraphs_and_soft_breaks() {
        let doc = parse_markdown("# H1\n\nline1\nline2\n\n###### H6\n\n---");
        assert_eq!(doc.root.len(), 4);
        assert_eq!(
            doc.blocks[doc.root[0] as usize],
            MdBlock::Heading {
                level: 1,
                runs: vec![plain_run("H1")],
            }
        );
        assert_eq!(
            doc.blocks[doc.root[1] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("line1\nline2")],
            }
        );
        assert_eq!(
            doc.blocks[doc.root[2] as usize],
            MdBlock::Heading {
                level: 6,
                runs: vec![plain_run("H6")],
            }
        );
        assert_eq!(doc.blocks[doc.root[3] as usize], MdBlock::ThematicBreak);
    }

    #[test]
    fn parses_inline_styles_and_merges_adjacent_runs() {
        let doc = parse_markdown("**bold *both* ~~all~~** and `code`");
        assert_eq!(doc.root.len(), 1);
        assert_eq!(
            doc.blocks[doc.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![
                    MdRun {
                        text: "bold ".to_string(),
                        bold: true,
                        italic: false,
                        strikethrough: false,
                        code: false,
                        link: None,
                        link_kind: MdLinkKind::None,
                    },
                    MdRun {
                        text: "both".to_string(),
                        bold: true,
                        italic: true,
                        strikethrough: false,
                        code: false,
                        link: None,
                        link_kind: MdLinkKind::None,
                    },
                    MdRun {
                        text: " ".to_string(),
                        bold: true,
                        italic: false,
                        strikethrough: false,
                        code: false,
                        link: None,
                        link_kind: MdLinkKind::None,
                    },
                    MdRun {
                        text: "all".to_string(),
                        bold: true,
                        italic: false,
                        strikethrough: true,
                        code: false,
                        link: None,
                        link_kind: MdLinkKind::None,
                    },
                    plain_run(" and "),
                    MdRun {
                        text: "code".to_string(),
                        bold: false,
                        italic: false,
                        strikethrough: false,
                        code: true,
                        link: None,
                        link_kind: MdLinkKind::None,
                    },
                ],
            }
        );

        let merged = parse_markdown("a &amp; b \\*c\\*");
        assert_eq!(
            merged.blocks[merged.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("a & b *c*")],
            }
        );
    }

    #[test]
    fn parses_fenced_and_unclosed_code_blocks() {
        let closed = parse_markdown("```rust\nfn a() {}\n```");
        assert_eq!(closed.root.len(), 1);
        assert_eq!(
            closed.blocks[closed.root[0] as usize],
            MdBlock::CodeBlock {
                lang: Some("rust".to_string()),
                code: "fn a() {}".to_string(),
            }
        );

        let unclosed = parse_markdown("```ts\nconst x = 1");
        assert_eq!(unclosed.root.len(), 1);
        assert_eq!(
            unclosed.blocks[unclosed.root[0] as usize],
            MdBlock::CodeBlock {
                lang: Some("ts".to_string()),
                code: "const x = 1".to_string(),
            }
        );

        let extra_info =
            parse_markdown("```\nplain\n```\n\n```python title=\"demo\"\nprint(1)\n```");
        assert_eq!(extra_info.root.len(), 2);
        assert_eq!(
            extra_info.blocks[extra_info.root[0] as usize],
            MdBlock::CodeBlock {
                lang: None,
                code: "plain".to_string(),
            }
        );
        assert_eq!(
            extra_info.blocks[extra_info.root[1] as usize],
            MdBlock::CodeBlock {
                lang: Some("python".to_string()),
                code: "print(1)".to_string(),
            }
        );
    }

    #[test]
    fn parses_nested_lists_tasklists_and_blockquotes() {
        let md = "- [x] done\n- [ ] todo\n  1. sub one\n  2. sub two\n\n> quote\n> - item\n\n3. third\n4. fourth";
        let doc = parse_markdown(md);
        assert_eq!(doc.root.len(), 3);

        let MdBlock::List {
            ordered,
            start,
            items,
        } = &doc.blocks[doc.root[0] as usize]
        else {
            panic!("expected root[0] to be List");
        };
        assert!(!ordered);
        assert_eq!(*start, 1);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].checked, Some(true));
        assert_eq!(items[0].children.len(), 1);
        assert_eq!(
            doc.blocks[items[0].children[0] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("done")],
            }
        );

        assert_eq!(items[1].checked, Some(false));
        assert_eq!(items[1].children.len(), 2);
        assert_eq!(
            doc.blocks[items[1].children[0] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("todo")],
            }
        );
        let MdBlock::List {
            ordered: sub_ordered,
            start: sub_start,
            items: sub_items,
        } = &doc.blocks[items[1].children[1] as usize]
        else {
            panic!("expected nested ordered List");
        };
        assert!(*sub_ordered);
        assert_eq!(*sub_start, 1);
        assert_eq!(sub_items.len(), 2);
        assert_eq!(sub_items[0].checked, None);
        assert_eq!(
            doc.blocks[sub_items[0].children[0] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("sub one")],
            }
        );

        let MdBlock::BlockQuote { children } = &doc.blocks[doc.root[1] as usize] else {
            panic!("expected root[1] to be BlockQuote");
        };
        assert_eq!(children.len(), 2);
        assert_eq!(
            doc.blocks[children[0] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("quote")],
            }
        );
        let MdBlock::List {
            ordered: q_ordered,
            items: q_items,
            ..
        } = &doc.blocks[children[1] as usize]
        else {
            panic!("expected List inside BlockQuote");
        };
        assert!(!q_ordered);
        assert_eq!(q_items.len(), 1);
        assert_eq!(
            doc.blocks[q_items[0].children[0] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("item")],
            }
        );

        let MdBlock::List {
            ordered: third_ordered,
            start: third_start,
            items: third_items,
        } = &doc.blocks[doc.root[2] as usize]
        else {
            panic!("expected root[2] to be ordered List");
        };
        assert!(*third_ordered);
        assert_eq!(*third_start, 3);
        assert_eq!(third_items.len(), 2);
        assert_eq!(
            doc.blocks[third_items[0].children[0] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("third")],
            }
        );
    }

    #[test]
    fn parses_gfm_table_with_alignments_and_inline_runs() {
        let md = "| A | B | C |\n|:---|:---:|---:|\n| **1** | `2` | 3 |";
        let doc = parse_markdown(md);
        assert_eq!(doc.root.len(), 1);
        assert_eq!(
            doc.blocks[doc.root[0] as usize],
            MdBlock::Table {
                alignments: vec![MdAlign::Left, MdAlign::Center, MdAlign::Right],
                headers: vec![
                    MdTableCell {
                        runs: vec![plain_run("A")],
                    },
                    MdTableCell {
                        runs: vec![plain_run("B")],
                    },
                    MdTableCell {
                        runs: vec![plain_run("C")],
                    },
                ],
                rows: vec![vec![
                    MdTableCell {
                        runs: vec![MdRun {
                            text: "1".to_string(),
                            bold: true,
                            italic: false,
                            strikethrough: false,
                            code: false,
                            link: None,
                            link_kind: MdLinkKind::None,
                        }],
                    },
                    MdTableCell {
                        runs: vec![MdRun {
                            text: "2".to_string(),
                            bold: false,
                            italic: false,
                            strikethrough: false,
                            code: true,
                            link: None,
                            link_kind: MdLinkKind::None,
                        }],
                    },
                    MdTableCell {
                        runs: vec![plain_run("3")],
                    },
                ]],
            }
        );
    }

    #[test]
    fn sanitizes_unsafe_links_raw_html_images_and_bare_urls() {
        assert_eq!(
            sanitize_link_url("  https://example.com/a "),
            Some("https://example.com/a".to_string())
        );
        assert_eq!(
            sanitize_link_url("HTTP://example.com"),
            Some("HTTP://example.com".to_string())
        );
        assert_eq!(
            sanitize_link_url("MAILTO:a@b.c"),
            Some("MAILTO:a@b.c".to_string())
        );
        assert_eq!(sanitize_link_url("javascript:alert(1)"), None);
        assert_eq!(sanitize_link_url("data:text/html,x"), None);
        assert_eq!(sanitize_link_url("file:///etc/passwd"), None);
        assert_eq!(sanitize_link_url("https://example.com/\nfoo"), None);
        assert_eq!(sanitize_link_url(""), None);

        let links_doc = parse_markdown(
            "[ok](https://example.com) [mail](MAILTO:a@b.c) [xss](javascript:alert(1)) [data](data:text/html,x)",
        );
        let MdBlock::Paragraph { runs } = &links_doc.blocks[links_doc.root[0] as usize] else {
            panic!("expected Paragraph");
        };
        assert_eq!(
            runs,
            &vec![
                MdRun {
                    text: "ok".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://example.com".to_string()),
                    link_kind: MdLinkKind::External,
                },
                plain_run(" "),
                MdRun {
                    text: "mail".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("MAILTO:a@b.c".to_string()),
                    link_kind: MdLinkKind::External,
                },
                plain_run(" xss data"),
            ]
        );

        let html_doc = parse_markdown("<script>alert(1)</script>");
        assert_eq!(html_doc.root.len(), 1);
        let MdBlock::Paragraph { runs: html_runs } = &html_doc.blocks[html_doc.root[0] as usize]
        else {
            panic!("expected Paragraph for raw HTML");
        };
        assert_eq!(concat_runs(html_runs), "<script>alert(1)</script>");

        let inline_html_doc = parse_markdown("before <img src=x onerror=alert(1)> after");
        let MdBlock::Paragraph {
            runs: inline_html_runs,
        } = &inline_html_doc.blocks[inline_html_doc.root[0] as usize]
        else {
            panic!("expected Paragraph for inline HTML");
        };
        assert_eq!(
            concat_runs(inline_html_runs),
            "before <img src=x onerror=alert(1)> after"
        );

        let img_doc = parse_markdown("![diagram](https://example.com/a.png)");
        assert_eq!(
            img_doc.blocks[img_doc.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![MdRun {
                    text: "[diagram]".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://example.com/a.png".to_string()),
                    link_kind: MdLinkKind::External,
                }],
            }
        );

        let bare_doc = parse_markdown("see https://example.com/path).");
        assert_eq!(
            bare_doc.blocks[bare_doc.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![
                    plain_run("see "),
                    MdRun {
                        text: "https://example.com/path".to_string(),
                        bold: false,
                        italic: false,
                        strikethrough: false,
                        code: false,
                        link: Some("https://example.com/path".to_string()),
                        link_kind: MdLinkKind::External,
                    },
                    plain_run(")."),
                ],
            }
        );

        let non_boundary = parse_markdown("foohttps://example.com");
        assert_eq!(
            non_boundary.blocks[non_boundary.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![plain_run("foohttps://example.com")],
            }
        );
    }

    #[test]
    fn handles_deeply_nested_blockquotes_without_panic() {
        let input = format!("{}leaf", "> ".repeat(64));
        let doc = parse_markdown(&input);
        assert_eq!(doc.root.len(), 1);
        let mut idx = doc.root[0];
        let mut depth = 0usize;
        loop {
            match &doc.blocks[idx as usize] {
                MdBlock::BlockQuote { children } => {
                    assert_eq!(children.len(), 1);
                    depth += 1;
                    idx = children[0];
                }
                MdBlock::Paragraph { runs } => {
                    assert_eq!(runs, &vec![plain_run("leaf")]);
                    break;
                }
                other => panic!("unexpected block in deep blockquote: {other:?}"),
            }
        }
        assert_eq!(depth, 64);
    }

    #[test]
    fn handles_edge_cases_for_empty_input_images_tables_and_urls() {
        let empty = parse_markdown("");
        assert!(empty.blocks.is_empty());
        assert!(empty.root.is_empty());

        let img_empty_alt = parse_markdown(
            "![](https://example.com/a.png) ![](javascript:alert(1)) ![a\nb](https://example.com/b.png) [![badge](https://img.png)](https://target.com)",
        );
        let MdBlock::Paragraph { runs } = &img_empty_alt.blocks[img_empty_alt.root[0] as usize]
        else {
            panic!("expected Paragraph");
        };
        assert_eq!(
            runs,
            &vec![
                MdRun {
                    text: "[https://example.com/a.png]".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://example.com/a.png".to_string()),
                    link_kind: MdLinkKind::External,
                },
                plain_run(" [image] "),
                MdRun {
                    text: "[a b]".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://example.com/b.png".to_string()),
                    link_kind: MdLinkKind::External,
                },
                plain_run(" "),
                MdRun {
                    text: "[badge]".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://target.com".to_string()),
                    link_kind: MdLinkKind::External,
                },
            ]
        );

        let url_cases = parse_markdown(
            "(https://en.wikipedia.org/wiki/Rust_(lang)). **https://example.com** `https://code.invalid` [https://bait.com](javascript:alert(1))",
        );
        let MdBlock::Paragraph { runs: url_runs } = &url_cases.blocks[url_cases.root[0] as usize]
        else {
            panic!("expected Paragraph");
        };
        assert_eq!(
            url_runs,
            &vec![
                plain_run("("),
                MdRun {
                    text: "https://en.wikipedia.org/wiki/Rust_(lang)".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://en.wikipedia.org/wiki/Rust_(lang)".to_string()),
                    link_kind: MdLinkKind::External,
                },
                plain_run("). "),
                MdRun {
                    text: "https://example.com".to_string(),
                    bold: true,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://example.com".to_string()),
                    link_kind: MdLinkKind::External,
                },
                plain_run(" "),
                MdRun {
                    text: "https://code.invalid".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: true,
                    link: None,
                    link_kind: MdLinkKind::None,
                },
                plain_run(" https://bait.com"),
            ]
        );

        let header_only_table = parse_markdown("| H1 | H2 |\n| :--- | ---: |");
        assert_eq!(
            header_only_table.blocks[header_only_table.root[0] as usize],
            MdBlock::Table {
                alignments: vec![MdAlign::Left, MdAlign::Right],
                headers: vec![
                    MdTableCell {
                        runs: vec![plain_run("H1")],
                    },
                    MdTableCell {
                        runs: vec![plain_run("H2")],
                    },
                ],
                rows: vec![],
            }
        );
    }

    #[test]
    fn classifies_external_local_file_and_unsafe_links() {
        // External links
        assert_eq!(
            classify_link("https://example.com"),
            Some((MdLinkKind::External, "https://example.com".to_string()))
        );
        assert_eq!(
            classify_link("  HTTP://example.com/a "),
            Some((MdLinkKind::External, "HTTP://example.com/a".to_string()))
        );
        assert_eq!(
            classify_link("mailto:a@b.c"),
            Some((MdLinkKind::External, "mailto:a@b.c".to_string()))
        );
        assert_eq!(classify_link("https://"), None);
        assert_eq!(classify_link("http://"), None);
        assert_eq!(classify_link("mailto:"), None);

        // Local file links
        for valid_local in [
            "file:///repo/README.md#L1-L3",
            "file://localhost/tmp/a.png",
            "FILE://LOCALHOST/tmp/a.png",
            "/abs/path.md",
            r"C:\Users\a\doc.md",
            r"C:\repo\src\main.rs:10-20",
            "C:/Users/a/doc.md#L10",
            "./shot.png",
            "../parent/doc.md",
            "docs/spec.md#L10",
            "src/main.rs:42:8",
            "screenshot.png",
            "~/.claude/plans/plan.md",
        ] {
            assert_eq!(
                classify_link(valid_local),
                Some((MdLinkKind::LocalFile, valid_local.to_string())),
                "expected LocalFile for {valid_local:?}"
            );
        }

        // Rejected links
        for rejected in [
            "//cdn.example.com/a.js",
            r"\\evil.com\share\a",
            r"\Windows\win.ini",
            "file://evil.com/share/a",
            "file://127.0.0.1/etc/passwd",
            "file:////evil.com/share",
            "file://localhost//evil.com/share",
            "file:///%5C%5Cevil.com/share",
            "file:///%5c%5cevil.com/share",
            "file:///%2Fevil.com/share",
            r"file:///\evil.com/share",
            "file:///tmp/a%00b",
            "file:///",
            "file://localhost/",
            "file:/etc/passwd",
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "data:text/html,x",
            "vbscript:x",
            "blob:https://example.com/id",
            "about:blank",
            "tel:+123456",
            "tel:12345",
            "ftp://example.com/a",
            "C:relative.txt",
            "#section",
            "?query=1",
            "",
            "   ",
            "docs/a.md\n",
            "docs/a\0b.md",
            "docs/a\x7fb.md",
            "docs/a\u{9b}b.md",
        ] {
            assert_eq!(
                classify_link(rejected),
                None,
                "expected None for {rejected:?}"
            );
        }
    }

    #[test]
    fn parses_file_link_targets_and_line_anchors() {
        assert_eq!(
            parse_file_link_target("file:///repo/a.rs#L42"),
            FileLinkTarget {
                raw_path: "file:///repo/a.rs".to_string(),
                line_start: Some(42),
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target("docs/a.md#L10-L25"),
            FileLinkTarget {
                raw_path: "docs/a.md".to_string(),
                line_start: Some(10),
                line_end: Some(25),
            }
        );
        assert_eq!(
            parse_file_link_target("docs/a.md#L10-25"),
            FileLinkTarget {
                raw_path: "docs/a.md".to_string(),
                line_start: Some(10),
                line_end: Some(25),
            }
        );
        assert_eq!(
            parse_file_link_target("docs/a.md#L10-L10"),
            FileLinkTarget {
                raw_path: "docs/a.md".to_string(),
                line_start: Some(10),
                line_end: Some(10),
            }
        );
        assert_eq!(
            parse_file_link_target("src/main.rs:42"),
            FileLinkTarget {
                raw_path: "src/main.rs".to_string(),
                line_start: Some(42),
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target("src/main.rs:42:8"),
            FileLinkTarget {
                raw_path: "src/main.rs".to_string(),
                line_start: Some(42),
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target(r"C:\repo\src\main.rs:10-20"),
            FileLinkTarget {
                raw_path: r"C:\repo\src\main.rs".to_string(),
                line_start: Some(10),
                line_end: Some(20),
            }
        );
        assert_eq!(
            parse_file_link_target(r"C:\repo\src\main.rs:42:8"),
            FileLinkTarget {
                raw_path: r"C:\repo\src\main.rs".to_string(),
                line_start: Some(42),
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target(r"C:\repo\src\main.rs"),
            FileLinkTarget {
                raw_path: r"C:\repo\src\main.rs".to_string(),
                line_start: None,
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target("docs/设计 #1/截图 01.png"),
            FileLinkTarget {
                raw_path: "docs/设计 #1/截图 01.png".to_string(),
                line_start: None,
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target("docs/设计 #1/a.rs#L42"),
            FileLinkTarget {
                raw_path: "docs/设计 #1/a.rs".to_string(),
                line_start: Some(42),
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target("docs/设计 #1/a.rs:12"),
            FileLinkTarget {
                raw_path: "docs/设计 #1/a.rs".to_string(),
                line_start: Some(12),
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target("docs/a.md#section"),
            FileLinkTarget {
                raw_path: "docs/a.md#section".to_string(),
                line_start: None,
                line_end: None,
            }
        );
        assert_eq!(
            parse_file_link_target("docs/a.md#sec:1"),
            FileLinkTarget {
                raw_path: "docs/a.md#sec:1".to_string(),
                line_start: None,
                line_end: None,
            }
        );

        // 0-based, reversed, overflow, and degenerate inputs are rejected cleanly (no strip)
        for unchanged in [
            "docs/a.md#L0",
            "docs/a.md#L0-L10",
            "docs/a.md#L25-L10",
            "src/main.rs:0",
            "src/main.rs:0:8",
            "src/main.rs:0-10",
            "src/main.rs:20-10",
            "docs/a.md#L99999999999999",
            "C:42",
            "#L42",
            ":42",
        ] {
            assert_eq!(
                parse_file_link_target(unchanged),
                FileLinkTarget {
                    raw_path: unchanged.to_string(),
                    line_start: None,
                    line_end: None,
                },
                "expected unchanged target for {unchanged:?}"
            );
        }
    }

    #[test]
    fn parses_local_file_links_and_image_block_promotion() {
        // Standalone local image paragraph promotes to MdBlock::Image
        let standalone = parse_markdown("![shot](./a.png)");
        assert_eq!(standalone.root.len(), 1);
        assert_eq!(
            standalone.blocks[standalone.root[0] as usize],
            MdBlock::Image {
                alt: "shot".to_string(),
                src: "./a.png".to_string(),
            }
        );

        // Standalone local image with empty alt
        let empty_alt = parse_markdown("![](file:///repo/shot.png)");
        assert_eq!(
            empty_alt.blocks[empty_alt.root[0] as usize],
            MdBlock::Image {
                alt: String::new(),
                src: "file:///repo/shot.png".to_string(),
            }
        );

        // Standalone local image inside blockquote and tight list item
        let nested = parse_markdown("> ![q](./q.png)\n\n- ![li](./li.png)");
        assert_eq!(nested.root.len(), 2);
        let MdBlock::BlockQuote { children } = &nested.blocks[nested.root[0] as usize] else {
            panic!("expected BlockQuote");
        };
        assert_eq!(
            nested.blocks[children[0] as usize],
            MdBlock::Image {
                alt: "q".to_string(),
                src: "./q.png".to_string(),
            }
        );
        let MdBlock::List { items, .. } = &nested.blocks[nested.root[1] as usize] else {
            panic!("expected List");
        };
        assert_eq!(
            nested.blocks[items[0].children[0] as usize],
            MdBlock::Image {
                alt: "li".to_string(),
                src: "./li.png".to_string(),
            }
        );

        // Inline local image stays Paragraph with LocalFile MdRun
        let inline = parse_markdown("see ![shot](./a.png) here");
        assert_eq!(
            inline.blocks[inline.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![
                    plain_run("see "),
                    MdRun {
                        text: "[shot]".to_string(),
                        bold: false,
                        italic: false,
                        strikethrough: false,
                        code: false,
                        link: Some("./a.png".to_string()),
                        link_kind: MdLinkKind::LocalFile,
                    },
                    plain_run(" here"),
                ],
            }
        );

        // Two local images in one paragraph stay Paragraph
        let two_imgs = parse_markdown("![a](./a.png) ![b](./b.png)");
        assert!(matches!(
            two_imgs.blocks[two_imgs.root[0] as usize],
            MdBlock::Paragraph { .. }
        ));

        // Standalone external image NEVER promotes to MdBlock::Image
        let external = parse_markdown("![ext](https://example.com/a.png)");
        assert_eq!(
            external.blocks[external.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![MdRun {
                    text: "[ext]".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://example.com/a.png".to_string()),
                    link_kind: MdLinkKind::External,
                }],
            }
        );

        // Local image wrapped in an outer external link stays Paragraph with External link
        let linked_img = parse_markdown("[![shot](./a.png)](https://target.com)");
        assert_eq!(
            linked_img.blocks[linked_img.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![MdRun {
                    text: "[shot]".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("https://target.com".to_string()),
                    link_kind: MdLinkKind::External,
                }],
            }
        );

        // Normal link whose label is "[shot]" must NOT be confused with an image
        let link_with_brackets = parse_markdown("[[shot]](./a.png)");
        assert_eq!(
            link_with_brackets.blocks[link_with_brackets.root[0] as usize],
            MdBlock::Paragraph {
                runs: vec![MdRun {
                    text: "[shot]".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("./a.png".to_string()),
                    link_kind: MdLinkKind::LocalFile,
                }],
            }
        );

        // Local link and external link in same paragraph keep distinct link_kind
        let mixed_links = parse_markdown(
            "[spec](docs/spec.md#L10)[ext](https://example.com) [abs](file:///repo/a.rs#L42)",
        );
        let MdBlock::Paragraph { runs } = &mixed_links.blocks[mixed_links.root[0] as usize] else {
            panic!("expected Paragraph");
        };
        assert_eq!(runs.len(), 4);
        assert_eq!(runs[0].link_kind, MdLinkKind::LocalFile);
        assert_eq!(runs[0].link.as_deref(), Some("docs/spec.md#L10"));
        assert_eq!(runs[1].link_kind, MdLinkKind::External);
        assert_eq!(runs[1].link.as_deref(), Some("https://example.com"));
        assert_eq!(runs[2].link_kind, MdLinkKind::None);
        assert_eq!(runs[3].link_kind, MdLinkKind::LocalFile);
        assert_eq!(runs[3].link.as_deref(), Some("file:///repo/a.rs#L42"));

        // Local images inside headings and table cells remain inline LocalFile runs
        let heading_and_table = parse_markdown(
            "# ![icon](./icon.png)\n\n| Col |\n| --- |\n| ![cell](./cell.png) |",
        );
        assert_eq!(heading_and_table.root.len(), 2);
        assert_eq!(
            heading_and_table.blocks[heading_and_table.root[0] as usize],
            MdBlock::Heading {
                level: 1,
                runs: vec![MdRun {
                    text: "[icon]".to_string(),
                    bold: false,
                    italic: false,
                    strikethrough: false,
                    code: false,
                    link: Some("./icon.png".to_string()),
                    link_kind: MdLinkKind::LocalFile,
                }],
            }
        );
        let MdBlock::Table { rows, .. } =
            &heading_and_table.blocks[heading_and_table.root[1] as usize]
        else {
            panic!("expected Table");
        };
        assert_eq!(
            rows[0][0].runs,
            vec![MdRun {
                text: "[cell]".to_string(),
                bold: false,
                italic: false,
                strikethrough: false,
                code: false,
                link: Some("./cell.png".to_string()),
                link_kind: MdLinkKind::LocalFile,
            }]
        );

        // push_merged_run never coalesces runs whose link_kind differs
        let mut merged_runs = Vec::new();
        push_merged_run(
            &mut merged_runs,
            MdRun {
                text: "a".to_string(),
                bold: false,
                italic: false,
                strikethrough: false,
                code: false,
                link: Some("x".to_string()),
                link_kind: MdLinkKind::LocalFile,
            },
        );
        push_merged_run(
            &mut merged_runs,
            MdRun {
                text: "b".to_string(),
                bold: false,
                italic: false,
                strikethrough: false,
                code: false,
                link: Some("x".to_string()),
                link_kind: MdLinkKind::External,
            },
        );
        assert_eq!(merged_runs.len(), 2);
        assert_eq!(merged_runs[0].link_kind, MdLinkKind::LocalFile);
        assert_eq!(merged_runs[1].link_kind, MdLinkKind::External);
    }
}
