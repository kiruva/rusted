//! Markdown preview (VS Code style): pulldown-cmark → a small block tree → egui widgets.
use crate::theme::{theme, tk};
use egui::{RichText, Stroke};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
    /// an inline image (`![alt](src)` or `<img>`); `text` is unused then
    pub image: Option<Img>,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Img {
    pub src: String,
    pub alt: String,
    pub width: Option<f32>,
    pub height: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading(u8, Vec<Span>),
    Para(Vec<Span>),
    Code { lang: String, text: String },
    List { start: Option<u64>, items: Vec<Item> },
    Quote(Vec<Block>),
    Table { aligns: Vec<Alignment>, head: Vec<Vec<Span>>, rows: Vec<Vec<Vec<Span>>> },
    Rule,
    /// `<p align="center">` / `<div align="center">` content
    Center(Vec<Block>),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Item {
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

/// Parse markdown into blocks.
pub fn parse(src: &str) -> Vec<Block> {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_FOOTNOTES;
    let mut b = Builder::default();
    for ev in Parser::new_ext(src, opts) {
        b.event(ev);
    }
    b.finish()
}

/// Containers being filled while walking the event stream.
enum Frame {
    Quote(Vec<Block>),
    List { start: Option<u64>, items: Vec<Item> },
    Item(Item),
    Table { aligns: Vec<Alignment>, head: Vec<Vec<Span>>, rows: Vec<Vec<Vec<Span>>>, in_head: bool },
}

#[derive(Default)]
struct Builder {
    out: Vec<Block>,
    stack: Vec<Frame>,
    /// inline text of the paragraph / heading / cell being read
    spans: Vec<Span>,
    style: Span,
    heading: Option<u8>,
    code: Option<(String, String)>,
    row: Vec<Vec<Span>>,
    /// raw HTML block being collected
    html: Option<String>,
    /// image whose alt text is being read
    image: Option<Img>,
}

impl Builder {
    fn push_block(&mut self, blk: Block) {
        match self.stack.last_mut() {
            Some(Frame::Quote(v)) => v.push(blk),
            Some(Frame::Item(it)) => it.blocks.push(blk),
            _ => self.out.push(blk),
        }
    }

    /// Text sitting directly in a list item (tight lists have no paragraph events).
    fn flush_loose(&mut self) {
        if !self.spans.is_empty() && matches!(self.stack.last(), Some(Frame::Item(_))) {
            let s = std::mem::take(&mut self.spans);
            self.push_block(Block::Para(s));
        }
    }

    fn text(&mut self, t: &str, code: bool) {
        if let Some((_, buf)) = &mut self.code {
            buf.push_str(t);
            return;
        }
        if let Some(img) = &mut self.image {
            img.alt.push_str(t);
            return;
        }
        let mut s = self.style.clone();
        s.code = code;
        s.text = t.to_string();
        // merge with the previous span when the style is the same
        if let Some(last) = self.spans.last_mut() {
            let same = last.image.is_none() && (last.bold, last.italic, last.strike, last.code, &last.link) == (s.bold, s.italic, s.strike, s.code, &s.link);
            if same {
                last.text.push_str(t);
                return;
            }
        }
        self.spans.push(s);
    }

    fn event(&mut self, ev: Event) {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => self.flush_loose(),
                Tag::Heading { level, .. } => {
                    self.heading = Some(match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        HeadingLevel::H4 => 4,
                        HeadingLevel::H5 => 5,
                        HeadingLevel::H6 => 6,
                    })
                }
                Tag::BlockQuote(_) => {
                    self.flush_loose();
                    self.stack.push(Frame::Quote(vec![]));
                }
                Tag::CodeBlock(kind) => {
                    self.flush_loose();
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => l.split([',', ' ']).next().unwrap_or("").to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    self.code = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    self.flush_loose();
                    self.stack.push(Frame::List { start, items: vec![] });
                }
                Tag::Item => self.stack.push(Frame::Item(Item::default())),
                Tag::Table(aligns) => self.stack.push(Frame::Table { aligns, head: vec![], rows: vec![], in_head: false }),
                Tag::TableHead => {
                    if let Some(Frame::Table { in_head, .. }) = self.stack.last_mut() {
                        *in_head = true;
                    }
                }
                Tag::TableRow => self.row.clear(),
                Tag::TableCell => self.spans.clear(),
                Tag::Emphasis => self.style.italic = true,
                Tag::Strong => self.style.bold = true,
                Tag::Strikethrough => self.style.strike = true,
                Tag::Link { dest_url, .. } => self.style.link = Some(dest_url.to_string()),
                Tag::Image { dest_url, .. } => self.image = Some(Img { src: dest_url.to_string(), ..Default::default() }),
                Tag::HtmlBlock => {
                    self.flush_loose();
                    self.html = Some(String::new());
                }
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::Paragraph => {
                    let s = std::mem::take(&mut self.spans);
                    self.push_block(Block::Para(s));
                }
                TagEnd::Heading(_) => {
                    let s = std::mem::take(&mut self.spans);
                    let l = self.heading.take().unwrap_or(1);
                    self.push_block(Block::Heading(l, s));
                }
                TagEnd::BlockQuote(_) => {
                    if let Some(Frame::Quote(v)) = self.stack.pop() {
                        self.push_block(Block::Quote(v));
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, mut text)) = self.code.take() {
                        if text.ends_with('\n') {
                            text.pop();
                        }
                        self.push_block(Block::Code { lang, text });
                    }
                }
                TagEnd::Item => {
                    self.flush_loose();
                    if let Some(Frame::Item(it)) = self.stack.pop() {
                        if let Some(Frame::List { items, .. }) = self.stack.last_mut() {
                            items.push(it);
                        }
                    }
                }
                TagEnd::List(_) => {
                    if let Some(Frame::List { start, items }) = self.stack.pop() {
                        self.push_block(Block::List { start, items });
                    }
                }
                TagEnd::TableCell => {
                    let s = std::mem::take(&mut self.spans);
                    self.row.push(s);
                }
                TagEnd::TableHead => {
                    let r = std::mem::take(&mut self.row);
                    if let Some(Frame::Table { head, in_head, .. }) = self.stack.last_mut() {
                        *head = r;
                        *in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    let r = std::mem::take(&mut self.row);
                    if let Some(Frame::Table { rows, in_head: false, .. }) = self.stack.last_mut() {
                        rows.push(r);
                    }
                }
                TagEnd::Table => {
                    if let Some(Frame::Table { aligns, head, rows, .. }) = self.stack.pop() {
                        self.push_block(Block::Table { aligns, head, rows });
                    }
                }
                TagEnd::Emphasis => self.style.italic = false,
                TagEnd::Strong => self.style.bold = false,
                TagEnd::Strikethrough => self.style.strike = false,
                TagEnd::Link => self.style.link = None,
                TagEnd::Image => {
                    if let Some(img) = self.image.take() {
                        self.spans.push(Span { image: Some(img), link: self.style.link.clone(), ..Default::default() });
                    }
                }
                TagEnd::HtmlBlock => {
                    if let Some(h) = self.html.take() {
                        for b in parse_html(&h) {
                            self.push_block(b);
                        }
                    }
                }
                _ => {}
            },
            Event::Text(t) => self.text(&t, false),
            Event::Code(t) => self.text(&t, true),
            Event::SoftBreak => self.text(" ", false),
            Event::HardBreak => self.text("\n", false),
            Event::Rule => self.push_block(Block::Rule),
            Event::TaskListMarker(done) => {
                if let Some(Frame::Item(it)) = self.stack.last_mut() {
                    it.task = Some(done);
                }
            }
            Event::Html(h) => match &mut self.html {
                Some(buf) => buf.push_str(&h),
                None => {
                    for b in parse_html(&h) {
                        self.push_block(b);
                    }
                }
            },
            Event::InlineHtml(h) => {
                let lower = h.to_ascii_lowercase();
                if lower.starts_with("<br") {
                    self.text("\n", false);
                } else if lower.starts_with("<img") {
                    let a = attrs(&h);
                    if let Some(img) = img_from(&a) {
                        self.spans.push(Span { image: Some(img), link: self.style.link.clone(), ..Default::default() });
                    }
                } else if lower.starts_with("<a ") {
                    self.style.link = attrs(&h).get("href").cloned();
                } else if lower.starts_with("</a") {
                    self.style.link = None;
                }
            }
            Event::FootnoteReference(r) => self.text(&format!("[{r}]"), false),
            Event::InlineMath(t) | Event::DisplayMath(t) => self.text(&t, true),
        }
    }

    fn finish(mut self) -> Vec<Block> {
        if !self.spans.is_empty() {
            let s = std::mem::take(&mut self.spans);
            self.out.push(Block::Para(s));
        }
        self.out
    }
}

// ---------------------------------------------------------------- HTML

/// Attributes of one tag: `<img src="a.png" width=128>` → {src: a.png, width: 128}.
fn attrs(tag: &str) -> std::collections::HashMap<String, String> {
    use std::sync::LazyLock;
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"([A-Za-z_:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>/]+))"#).unwrap());
    RE.captures_iter(tag)
        .map(|c| {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map_or("", |m| m.as_str());
            (c[1].to_ascii_lowercase(), v.to_string())
        })
        .collect()
}

fn img_from(a: &std::collections::HashMap<String, String>) -> Option<Img> {
    let px = |k: &str| a.get(k).and_then(|v| v.trim_end_matches("px").parse::<f32>().ok());
    Some(Img { src: a.get("src")?.clone(), alt: a.get("alt").cloned().unwrap_or_default(), width: px("width"), height: px("height") })
}

fn decode_entities(t: &str) -> String {
    t.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

/// The HTML GitHub READMEs use: centred blocks, headings, images, links, bold / italic / code, line breaks.
/// Anything else shows as its text.
pub fn parse_html(src: &str) -> Vec<Block> {
    use std::sync::LazyLock;
    static TOKENS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?s)<!--.*?-->|<(/?)([A-Za-z][A-Za-z0-9]*)([^>]*)>|([^<]+)").unwrap());
    let mut out: Vec<Block> = vec![];
    let mut spans: Vec<Span> = vec![];
    let mut style = Span::default();
    let mut heading: Option<u8> = None;
    let mut center = false;
    let flush = |spans: &mut Vec<Span>, heading: Option<u8>, out: &mut Vec<Block>| {
        // drop whitespace-only text between tags
        if spans.iter().any(|s| s.image.is_some() || !s.text.trim().is_empty()) {
            if let Some(f) = spans.first_mut() {
                f.text = f.text.trim_start().to_string();
            }
            if let Some(l) = spans.last_mut() {
                l.text = l.text.trim_end().to_string();
            }
            let s = std::mem::take(spans);
            out.push(match heading {
                Some(l) => Block::Heading(l, s),
                None => Block::Para(s),
            });
        }
        spans.clear();
    };
    for c in TOKENS.captures_iter(src) {
        if let Some(text) = c.get(4) {
            let t = decode_entities(text.as_str());
            let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            let t = if text.as_str().starts_with(char::is_whitespace) && !t.is_empty() { format!(" {t}") } else { t };
            let t = if text.as_str().ends_with(char::is_whitespace) && !t.trim().is_empty() { format!("{t} ") } else { t };
            if !t.is_empty() {
                spans.push(Span { text: t, ..style.clone() });
            }
            continue;
        }
        let Some(name) = c.get(2) else { continue }; // comment
        let closing = !c[1].is_empty();
        let name = name.as_str().to_ascii_lowercase();
        let a = attrs(c.get(3).map_or("", |m| m.as_str()));
        if !closing && a.get("align").is_some_and(|v| v.eq_ignore_ascii_case("center")) {
            center = true;
        }
        match (name.as_str(), closing) {
            ("img", _) => {
                if let Some(img) = img_from(&a) {
                    spans.push(Span { image: Some(img), link: style.link.clone(), ..Default::default() });
                }
            }
            ("a", false) => style.link = a.get("href").cloned(),
            ("a", true) => style.link = None,
            ("b" | "strong", c) => style.bold = !c,
            ("i" | "em", c) => style.italic = !c,
            ("code", c) => style.code = !c,
            ("s" | "del", c) => style.strike = !c,
            ("br", _) => spans.push(Span { text: "\n".into(), ..Default::default() }),
            (h, false) if h.len() == 2 && h.starts_with('h') && h.as_bytes()[1].is_ascii_digit() => {
                flush(&mut spans, heading, &mut out);
                heading = Some(h.as_bytes()[1] - b'0');
            }
            (h, true) if h.len() == 2 && h.starts_with('h') && h.as_bytes()[1].is_ascii_digit() => {
                flush(&mut spans, heading, &mut out);
                heading = None;
            }
            ("p" | "div" | "section" | "picture" | "details" | "summary" | "center", _) => {
                flush(&mut spans, heading, &mut out);
                center |= name == "center" && !closing;
            }
            _ => {}
        }
    }
    flush(&mut spans, heading, &mut out);
    if center { vec![Block::Center(out)] } else { out }
}

// ---------------------------------------------------------------- rendering

/// Cached preview of one buffer.
#[derive(Default)]
pub struct Preview {
    version: Option<u64>,
    blocks: Vec<Block>,
}

/// Per-draw state: where relative image paths start, and the link clicked this frame.
struct Cx {
    base: std::path::PathBuf,
    clicked: Option<String>,
}

impl Preview {
    /// Draw the preview of the file at `path` (re-parsed when `version` changes). Returns a clicked link.
    pub fn ui(&mut self, ui: &mut egui::Ui, path: &str, version: u64, text: impl FnOnce() -> String) -> Option<String> {
        if self.version != Some(version) {
            self.blocks = parse(&text());
            self.version = Some(version);
        }
        let base = std::path::Path::new(path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let mut cx = Cx { base, clicked: None };
        let th = theme();
        egui::Frame::new().fill(th.bg).inner_margin(egui::Margin::symmetric(18, 10)).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt(("md", path)).auto_shrink([false; 2]).show(ui, |ui| {
                ui.set_max_width(860.0_f32.min(ui.available_width()));
                ui.spacing_mut().item_spacing.y = 6.0;
                blocks(ui, &self.blocks, &mut cx);
                ui.add_space(40.0);
            });
        });
        cx.clicked
    }
}

fn base() -> f32 {
    theme().font + 1.0
}

fn blocks(ui: &mut egui::Ui, bs: &[Block], cx: &mut Cx) {
    for b in bs {
        block(ui, b, cx);
    }
}

fn heading_size(level: u8) -> f32 {
    base() * [2.0, 1.55, 1.3, 1.12, 1.0, 0.92][(level as usize).clamp(1, 6) - 1]
}

fn block(ui: &mut egui::Ui, b: &Block, cx: &mut Cx) {
    let th = theme();
    match b {
        Block::Heading(level, spans) => {
            ui.add_space(if *level <= 2 { 10.0 } else { 6.0 });
            inline(ui, spans, heading_size(*level), true, true, cx);
            if *level <= 2 {
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, th.border));
                ui.add_space(4.0);
            }
        }
        Block::Para(spans) => inline(ui, spans, base(), false, true, cx),
        Block::Center(inner) => {
            for b in inner {
                let (spans, size, bold) = match b {
                    Block::Heading(l, s) => (s, heading_size(*l), true),
                    Block::Para(s) => (s, base(), false),
                    other => {
                        block(ui, other, cx);
                        continue;
                    }
                };
                centered(ui, &mut |ui: &mut egui::Ui, cx: &mut Cx| inline(ui, spans, size, bold, false, cx), cx);
            }
        }
        Block::Code { lang, text } => {
            egui::Frame::new().fill(th.raised).corner_radius(6).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !lang.is_empty() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(lang).small().weak());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("📋").on_hover_text("Copy").clicked() {
                                ui.ctx().copy_text(text.clone());
                            }
                        });
                    });
                }
                egui::ScrollArea::horizontal().id_salt(text.len() ^ ui.next_auto_id().value() as usize).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text).monospace().size(theme().font).color(tk(0xc0, 0xca, 0xf5))).extend());
                });
            });
        }
        Block::List { start, items } => {
            for (i, it) in items.iter().enumerate() {
                ui.horizontal_top(|ui| {
                    ui.add_space(6.0);
                    let marker = match (it.task, start) {
                        (Some(true), _) => "☑".to_string(),
                        (Some(false), _) => "☐".to_string(),
                        (None, Some(n)) => format!("{}.", n + i as u64),
                        (None, None) => "•".to_string(),
                    };
                    ui.add_sized([22.0, base() + 4.0], egui::Label::new(RichText::new(marker).size(base()).color(th.weak)));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        blocks(ui, &it.blocks, cx);
                    });
                });
            }
        }
        Block::Quote(inner) => {
            let r = egui::Frame::new().inner_margin(egui::Margin { left: 14, right: 4, top: 2, bottom: 2 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                blocks(ui, inner, cx);
            });
            let rect = r.response.rect;
            ui.painter().vline(rect.left() + 3.0, rect.y_range(), Stroke::new(3.0, th.accent.gamma_multiply(0.5)));
        }
        Block::Rule => {
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);
        }
        Block::Table { aligns, head, rows } => table(ui, aligns, head, rows, cx),
    }
}

/// Lay a row out centred: measure it in an invisible pass, then indent by half the slack.
fn centered(ui: &mut egui::Ui, add: &mut dyn FnMut(&mut egui::Ui, &mut Cx), cx: &mut Cx) {
    let width = {
        let mut probe = ui.new_child(egui::UiBuilder::new().sizing_pass().invisible());
        let mut scratch = Cx { base: cx.base.clone(), clicked: None };
        add(&mut probe, &mut scratch);
        probe.min_rect().width()
    };
    ui.horizontal(|ui| {
        ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
        add(ui, cx);
    });
}

fn table(ui: &mut egui::Ui, aligns: &[Alignment], head: &[Vec<Span>], rows: &[Vec<Vec<Span>>], cx: &mut Cx) {
    let th = theme();
    ui.add_space(4.0);
    egui::ScrollArea::horizontal().id_salt(ui.next_auto_id()).auto_shrink([true, true]).show(ui, |ui| {
        egui::Frame::new().stroke(Stroke::new(1.0, th.border)).corner_radius(6).inner_margin(egui::Margin::symmetric(4, 4)).show(ui, |ui| {
            egui::Grid::new(ui.next_auto_id()).striped(true).spacing([28.0, 10.0]).min_col_width(60.0).show(ui, |ui| {
                let cell = |ui: &mut egui::Ui, i: usize, spans: &[Span], bold: bool, cx: &mut Cx| {
                    let align = match aligns.get(i) {
                        Some(Alignment::Right) => egui::Align::Max,
                        Some(Alignment::Center) => egui::Align::Center,
                        _ => egui::Align::Min,
                    };
                    ui.with_layout(egui::Layout::top_down(align), |ui| {
                        egui::Frame::new().inner_margin(egui::Margin::symmetric(6, 0)).show(ui, |ui| inline(ui, spans, base(), bold, false, cx));
                    });
                };
                for (i, c) in head.iter().enumerate() {
                    cell(ui, i, c, true, cx);
                }
                ui.end_row();
                for r in rows {
                    for (i, c) in r.iter().enumerate() {
                        cell(ui, i, c, false, cx);
                    }
                    ui.end_row();
                }
            });
        });
    });
    ui.add_space(4.0);
}

/// Where an image's `src` points: web URLs as they are (fetched in the background), `file://` for
/// local paths, None for what can't be loaded (`data:` URIs).
fn image_uri(src: &str, base: &std::path::Path) -> Option<String> {
    if src.starts_with("http://") || src.starts_with("https://") {
        return Some(src.to_string());
    }
    if src.starts_with("data:") {
        return None;
    }
    let p = src.strip_prefix("file://").unwrap_or(src);
    let p = std::path::Path::new(p);
    let abs = if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
    Some(format!("file://{}", abs.display()))
}

fn image(ui: &mut egui::Ui, img: &Img, link: Option<&String>, cx: &mut Cx) {
    let th = theme();
    let r = match image_uri(&img.src, &cx.base) {
        Some(uri) => {
            let max_w = ui.available_width().max(40.0);
            let mut im = egui::Image::new(uri).max_width(max_w);
            im = match (img.width, img.height) {
                (Some(w), Some(h)) => im.fit_to_exact_size(egui::vec2(w.min(max_w), h * (w.min(max_w) / w))),
                (Some(w), None) => im.max_width(w.min(max_w)),
                (None, Some(h)) => im.max_height(h),
                // natural size, shrunk to the column
                (None, None) => im.fit_to_original_size(1.0).max_width(max_w),
            };
            let im = if img.alt.is_empty() { im } else { im.alt_text(&img.alt) };
            ui.add(im.sense(egui::Sense::click()))
        }
        // nothing to load: show the alt text as a chip
        None => {
            let text = if img.alt.is_empty() { "image".to_string() } else { img.alt.clone() };
            egui::Frame::new()
                .fill(th.raised)
                .corner_radius(4)
                .inner_margin(egui::Margin::symmetric(6, 1))
                .show(ui, |ui| ui.add(egui::Label::new(RichText::new(format!("🖼 {text}")).small().color(th.weak)).sense(egui::Sense::click())))
                .inner
        }
    };
    let target = link.cloned().or_else(|| (img.src.starts_with("http") && link.is_none()).then(|| img.src.clone()));
    if let Some(t) = target {
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if r.on_hover_text(&t).clicked() {
            cx.clicked = Some(t);
        }
    }
}

/// A run of styled text: one wrapped paragraph, or (`wrap: false`) a single line for table cells and centred rows.
fn inline(ui: &mut egui::Ui, spans: &[Span], size: f32, bold: bool, wrap: bool, cx: &mut Cx) {
    let th = theme();
    let mut body = |ui: &mut egui::Ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for s in spans {
            if let Some(img) = &s.image {
                image(ui, img, s.link.as_ref(), cx);
                continue;
            }
            let mut t = RichText::new(&s.text).size(if s.code { size - 1.0 } else { size });
            if s.code {
                t = t.monospace().background_color(th.raised).color(tk(0xff, 0x9e, 0x64));
            } else if bold || s.bold {
                t = t.strong().color(th.fg);
            }
            if s.italic {
                t = t.italics();
            }
            if s.strike {
                t = t.strikethrough();
            }
            let label = if wrap { egui::Label::new(t.clone()) } else { egui::Label::new(t.clone()).extend() };
            match &s.link {
                Some(url) => {
                    let label = if wrap { egui::Label::new(t.color(th.accent)) } else { egui::Label::new(t.color(th.accent)).extend() };
                    let r = ui.add(label.sense(egui::Sense::click())).on_hover_text(url);
                    if r.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if r.clicked() {
                        cx.clicked = Some(url.clone());
                    }
                }
                None => {
                    ui.add(label);
                }
            }
        }
        if spans.is_empty() {
            ui.label(RichText::new(" ").size(size));
        }
    };
    if wrap {
        ui.horizontal_wrapped(|ui| body(ui));
    } else {
        ui.horizontal(|ui| body(ui));
    }
}

/// Files the preview can render.
pub fn is_markdown(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdown" | "mkd")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn headings_paragraphs_code() {
        let b = parse("# Title\n\nHello **bold** and `code`.\n\n```rust\nfn main() {}\n```\n");
        assert!(matches!(&b[0], Block::Heading(1, s) if plain(s) == "Title"));
        let Block::Para(p) = &b[1] else { panic!("{b:?}") };
        assert_eq!(plain(p), "Hello bold and code.");
        assert!(p.iter().any(|s| s.bold && s.text == "bold"));
        assert!(p.iter().any(|s| s.code && s.text == "code"));
        assert_eq!(b[2], Block::Code { lang: "rust".into(), text: "fn main() {}".into() });
    }

    #[test]
    fn nested_lists_tasks_quotes_tables() {
        let b = parse("- a\n  - b\n- [x] done\n\n> quoted\n\n| x | y |\n|--:|---|\n| 1 | 2 |\n");
        let Block::List { start: None, items } = &b[0] else { panic!("{b:?}") };
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0].blocks[1], Block::List { items, .. } if items.len() == 1));
        assert_eq!(items[1].task, Some(true));
        assert!(matches!(&b[1], Block::Quote(q) if matches!(&q[0], Block::Para(s) if plain(s) == "quoted")));
        let Block::Table { aligns, head, rows } = &b[2] else { panic!("{b:?}") };
        assert_eq!(aligns[0], Alignment::Right);
        assert_eq!(plain(&head[1]), "y");
        assert_eq!(plain(&rows[0][0]), "1");
    }

    #[test]
    fn links() {
        let b = parse("see [docs](https://example.com) and ![img](a.png)");
        let Block::Para(p) = &b[0] else { panic!() };
        assert!(p.iter().any(|s| s.link.as_deref() == Some("https://example.com") && s.text == "docs"));
        assert!(p.iter().any(|s| s.image.as_ref().is_some_and(|i| i.src == "a.png" && i.alt == "img")));
    }

    #[test]
    fn github_style_html_header() {
        let b = parse("<p align=\"center\">\n  <img src=\"assets/icon.svg\" width=\"128\" height=\"128\" alt=\"icon\">\n</p>\n\n<h1 align=\"center\">rusted</h1>\n\n<p align=\"center\"><a href=\"https://x/ci\"><img src=\"https://x/badge.svg\" alt=\"CI\"></a></p>\n\n<!-- hidden -->\n");
        let Block::Center(c) = &b[0] else { panic!("{b:?}") };
        let Block::Para(p) = &c[0] else { panic!("{c:?}") };
        let img = p[0].image.as_ref().unwrap();
        assert_eq!((img.src.as_str(), img.width, img.height), ("assets/icon.svg", Some(128.0), Some(128.0)));
        assert!(matches!(&b[1], Block::Center(c) if matches!(&c[0], Block::Heading(1, s) if plain(s) == "rusted")));
        let Block::Center(c) = &b[2] else { panic!("{b:?}") };
        let Block::Para(p) = &c[0] else { panic!() };
        assert_eq!(p[0].link.as_deref(), Some("https://x/ci"));
        assert_eq!(b.len(), 3, "comment is dropped: {b:?}");
    }

    #[test]
    fn image_paths() {
        let base = std::path::Path::new("/r");
        assert_eq!(image_uri("docs/a.png", base).as_deref(), Some("file:///r/docs/a.png"));
        assert_eq!(image_uri("/abs/a.png", base).as_deref(), Some("file:///abs/a.png"));
        assert_eq!(image_uri("https://x/a.png", base).as_deref(), Some("https://x/a.png"));
        assert_eq!(image_uri("data:image/png;base64,AAAA", base), None);
    }

    /// Lay out a document with every block kind for a few frames (no window needed).
    #[test]
    fn renders_headless() {
        let doc = "<p align=\"center\"><img src=\"x.svg\" width=\"64\"></p>\n\n# T\n\n![shot](a.png)\n\nPara *it* **b** ~~s~~ `c` [l](x.md)\n\n## Sub\n\n- a\n  1. n\n- [ ] t\n\n> q\n\n```rust\nfn f() {}\n```\n\n| a | b |\n|:-:|--:|\n| 1 | 2 |\n\n---\n\n<div>x</div>\n";
        let ctx = egui::Context::default();
        let mut p = Preview::default();
        for _ in 0..3 {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                p.ui(ui, "doc.md", 1, || doc.to_string());
            })
            .textures_delta
            .clear();
        }
        assert!(p.blocks.len() >= 8, "{:?}", p.blocks);
    }
}
