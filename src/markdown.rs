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
    Html(String),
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
        let mut s = self.style.clone();
        s.code = code;
        s.text = t.to_string();
        // merge with the previous span when the style is the same
        if let Some(last) = self.spans.last_mut() {
            let same = (last.bold, last.italic, last.strike, last.code, &last.link) == (s.bold, s.italic, s.strike, s.code, &s.link);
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
                Tag::Image { dest_url, .. } => {
                    self.style.link = Some(dest_url.to_string());
                    self.text("🖼 ", false);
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
                TagEnd::Link | TagEnd::Image => self.style.link = None,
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
            Event::Html(h) => {
                let h = h.trim();
                // comments are invisible in rendered markdown
                if !h.is_empty() && !h.starts_with("<!--") {
                    self.push_block(Block::Html(h.to_string()));
                }
            }
            Event::InlineHtml(h) => {
                if h.eq_ignore_ascii_case("<br>") || h.eq_ignore_ascii_case("<br/>") || h.eq_ignore_ascii_case("<br />") {
                    self.text("\n", false);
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

// ---------------------------------------------------------------- rendering

/// Cached preview of one buffer.
#[derive(Default)]
pub struct Preview {
    version: Option<u64>,
    blocks: Vec<Block>,
}

impl Preview {
    /// Draw the preview of `text` (re-parsed when `version` changes). Returns a clicked link.
    pub fn ui(&mut self, ui: &mut egui::Ui, id: &str, version: u64, text: impl FnOnce() -> String) -> Option<String> {
        if self.version != Some(version) {
            self.blocks = parse(&text());
            self.version = Some(version);
        }
        let mut clicked = None;
        let th = theme();
        egui::Frame::new().fill(th.bg).inner_margin(egui::Margin::symmetric(18, 10)).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt(("md", id)).auto_shrink([false; 2]).show(ui, |ui| {
                ui.set_max_width(860.0_f32.min(ui.available_width()));
                ui.spacing_mut().item_spacing.y = 6.0;
                blocks(ui, &self.blocks, &mut clicked);
                ui.add_space(40.0);
            });
        });
        clicked
    }
}

fn base() -> f32 {
    theme().font + 1.0
}

fn blocks(ui: &mut egui::Ui, bs: &[Block], clicked: &mut Option<String>) {
    for b in bs {
        block(ui, b, clicked);
    }
}

fn block(ui: &mut egui::Ui, b: &Block, clicked: &mut Option<String>) {
    let th = theme();
    match b {
        Block::Heading(level, spans) => {
            let size = base() * [2.0, 1.55, 1.3, 1.12, 1.0, 0.92][(*level as usize - 1).min(5)];
            ui.add_space(if *level <= 2 { 10.0 } else { 6.0 });
            inline(ui, spans, size, true, clicked);
            if *level <= 2 {
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, th.border));
                ui.add_space(4.0);
            }
        }
        Block::Para(spans) => inline(ui, spans, base(), false, clicked),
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
                        blocks(ui, &it.blocks, clicked);
                    });
                });
            }
        }
        Block::Quote(inner) => {
            let r = egui::Frame::new().inner_margin(egui::Margin { left: 14, right: 4, top: 2, bottom: 2 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                blocks(ui, inner, clicked);
            });
            let rect = r.response.rect;
            ui.painter().vline(rect.left() + 3.0, rect.y_range(), Stroke::new(3.0, th.accent.gamma_multiply(0.5)));
        }
        Block::Rule => {
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);
        }
        Block::Html(h) => {
            ui.label(RichText::new(h).monospace().small().weak());
        }
        Block::Table { aligns, head, rows } => {
            egui::Frame::new().stroke(Stroke::new(1.0, th.border)).corner_radius(4).inner_margin(6).show(ui, |ui| {
                egui::Grid::new(ui.next_auto_id()).striped(true).spacing([18.0, 6.0]).show(ui, |ui| {
                    let cell = |ui: &mut egui::Ui, i: usize, spans: &Vec<Span>, bold: bool, clicked: &mut Option<String>| {
                        let align = match aligns.get(i) {
                            Some(Alignment::Right) => egui::Align::Max,
                            Some(Alignment::Center) => egui::Align::Center,
                            _ => egui::Align::Min,
                        };
                        ui.with_layout(egui::Layout::top_down(align), |ui| inline(ui, spans, base(), bold, clicked));
                    };
                    for (i, c) in head.iter().enumerate() {
                        cell(ui, i, c, true, clicked);
                    }
                    ui.end_row();
                    for r in rows {
                        for (i, c) in r.iter().enumerate() {
                            cell(ui, i, c, false, clicked);
                        }
                        ui.end_row();
                    }
                });
            });
        }
    }
}

/// A run of styled text that wraps as one paragraph.
fn inline(ui: &mut egui::Ui, spans: &[Span], size: f32, bold: bool, clicked: &mut Option<String>) {
    let th = theme();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for s in spans {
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
            match &s.link {
                Some(url) => {
                    let r = ui.add(egui::Label::new(t.color(th.accent)).sense(egui::Sense::click())).on_hover_text(url);
                    if r.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if r.clicked() {
                        *clicked = Some(url.clone());
                    }
                }
                None => {
                    ui.label(t);
                }
            }
        }
        if spans.is_empty() {
            ui.label(RichText::new(" ").size(size));
        }
    });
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
        assert!(p.iter().any(|s| s.link.as_deref() == Some("a.png")));
    }

    /// Lay out a document with every block kind for a few frames (no window needed).
    #[test]
    fn renders_headless() {
        let doc = "# T\n\nPara *it* **b** ~~s~~ `c` [l](x.md)\n\n## Sub\n\n- a\n  1. n\n- [ ] t\n\n> q\n\n```rust\nfn f() {}\n```\n\n| a | b |\n|:-:|--:|\n| 1 | 2 |\n\n---\n\n<div>x</div>\n";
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
