//! What a web field's selection is formatted as: headings, lists, quotes, links, bold, italics,
//! strikethrough and code, read from UI Automation's tree of the field.
//!
//! UI Automation reports a web page's elements with a control type and Chromium's role for each
//! (`UIA_AriaRolePropertyId`: "paragraph", "heading", "list", "strong"), and its text in leaf
//! elements. Bold, italics, strikethrough and code are read from the text itself as well
//! (`FontWeight`, `IsItalic`, `StrikethroughStyle`, a monospace `FontName`), since an element such
//! as `<strong>` needn't be in the tree. The worker in `uia.rs` walks the elements that overlap the
//! selection into [`Element`]s, plain data, and [`rich`] turns them into the shared
//! [`supereditr_core::rich`] tree the other systems read, so a fix is written with the same HTML
//! and applied in place by the same rules.
//!
//! The tree is used only when its text is the selection's text exactly: UI Automation's text is
//! what the fix is checked against, so a tree that reads differently is no help and isn't trusted.

use supereditr_core::rich::{self, Object, Piece, Rich};

/// UI Automation's control types, as `CurrentControlType` reports them.
pub const HYPERLINK: i32 = 50005;
pub const LIST_ITEM: i32 = 50007;
pub const LIST: i32 = 50008;
pub const TEXT: i32 = 50020;
pub const HEADER: i32 = 50034;
/// `UIA_HeadingLevelPropertyId`'s values: `HeadingLevel1` is this plus one.
pub const HEADING_LEVEL_NONE: i32 = 80050;

/// An element inside a web field, as walked.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Element {
    pub control_type: i32,
    /// Chromium's role for it, lower case: "paragraph", "heading", "blockquote", "strong".
    pub role: String,
    /// What the element is called on screen, lower case: "paragraph", "blockquote".
    pub localized: String,
    /// `UIA_HeadingLevelPropertyId`, 1 to 9, for a heading.
    pub heading: Option<u8>,
    /// Where a link goes: its value.
    pub href: Option<String>,
    pub content: Content,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// The element's children that overlap the selection, in order.
    Children(Vec<Element>),
    /// A leaf: the part of its text inside the selection.
    Text(Leaf),
}

impl Default for Content {
    fn default() -> Self {
        Self::Children(Vec::new())
    }
}

/// The text of a leaf element inside the selection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Leaf {
    pub text: String,
    /// Where `text` starts in the leaf's own text, in characters: past the part before the
    /// selection.
    pub offset: usize,
    pub style: Style,
}

/// How a stretch of text is drawn, from its text attributes or the elements around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    /// Set in a monospace font.
    pub code: bool,
}

impl Style {
    fn with(self, other: Style) -> Style {
        Style {
            bold: self.bold || other.bold,
            italic: self.italic || other.italic,
            strike: self.strike || other.strike,
            code: self.code || other.code,
        }
    }
}

/// Whether a font, as `FontName` reports it, is monospace: what a page shows code in.
pub fn monospace(font: &str) -> bool {
    let font = font.to_ascii_lowercase();
    ["mono", "courier", "consolas", "menlo", "monaco", "cascadia", "lucida console", "fira code", "source code"]
        .iter()
        .any(|name| font.contains(name))
}

/// `UIA_FontWeightAttributeId`'s value for bold text: 600 (semibold) and above.
pub fn bold(weight: i32) -> bool {
    weight >= 600
}

/// The heading level `UIA_HeadingLevelPropertyId` reports, if it's a heading.
pub fn heading_level(value: i32) -> Option<u8> {
    u8::try_from(value - HEADING_LEVEL_NONE).ok().filter(|level| (1..=9).contains(level))
}

/// The tag an element stands for, whether it's a block, and the formatting it gives its text.
fn tag(element: &Element) -> (&'static str, bool, Style) {
    let named = |name: &str| element.role == name || element.localized == name;
    let style = Style::default();
    if let Some(level) = element.heading {
        // Headings are drawn bold: their text's weight isn't bold to keep.
        let tag = ["h1", "h2", "h3", "h4", "h5", "h6"][usize::from(level.clamp(1, 6) - 1)];
        return (tag, true, Style { bold: true, ..style });
    }
    match element.control_type {
        LIST => return (if named("ordered list") { "ol" } else { "ul" }, true, style),
        LIST_ITEM => return ("li", true, style),
        HYPERLINK => return ("a", false, style),
        _ => {}
    }
    if named("heading") {
        return ("h2", true, Style { bold: true, ..style });
    }
    if named("paragraph") {
        return ("p", true, style);
    }
    if named("blockquote") {
        return ("blockquote", true, style);
    }
    if named("strong") {
        return ("strong", false, Style { bold: true, ..style });
    }
    if named("emphasis") {
        return ("em", false, Style { italic: true, ..style });
    }
    if named("deletion") {
        return ("del", false, Style { strike: true, ..style });
    }
    if named("code") {
        return ("code", false, Style { code: true, ..style });
    }
    // Text and links are inline; anything else that holds elements (a group, a section) is a
    // block, as a page's <div>s are.
    let inline = matches!(element.control_type, TEXT | HYPERLINK | HEADER);
    (if inline { "span" } else { "div" }, !inline, style)
}

/// Whether `text`, the first text of a list item, is its bullet or number: "• ", "1. ", "a) ".
fn is_marker(text: &str) -> bool {
    let mark = text.trim_end();
    if mark.is_empty() || mark.len() == text.len() {
        return false;
    }
    let bullet = mark.chars().count() == 1 && mark.chars().all(|c| "•◦▪▫‣⁃●○■□–-*".contains(c));
    let number = mark
        .strip_suffix(['.', ')'])
        .is_some_and(|n| !n.is_empty() && n.len() <= 4 && n.chars().all(|c| c.is_ascii_alphanumeric()));
    bullet || number
}

/// Every leaf's text in `element`, in order.
fn text_of(element: &Element) -> String {
    match &element.content {
        Content::Text(leaf) => leaf.text.clone(),
        Content::Children(children) => children.iter().map(text_of).collect(),
    }
}

/// Whether `element` is a block or holds one.
fn holds_blocks(element: &Element) -> bool {
    match &element.content {
        Content::Text(_) => false,
        Content::Children(children) => tag(element).1 || children.iter().any(holds_blocks),
    }
}

/// Whether `element` is a code block: its leaves are drawn in a monospace font, but for blank ones
/// between them, and one at least is. An empty paragraph's line break isn't code.
fn all_code(element: &Element) -> bool {
    fn leaves(element: &Element, code: &mut bool) -> bool {
        match &element.content {
            Content::Text(leaf) => {
                *code |= leaf.style.code;
                leaf.style.code || leaf.text.trim().is_empty()
            }
            Content::Children(children) => !children.is_empty() && children.iter().all(|child| leaves(child, code)),
        }
    }
    let mut code = false;
    leaves(element, &mut code) && code
}

/// `elements` as pieces. `around` is the formatting the elements around them give; a leaf is
/// wrapped in what its own text attributes add to that. Leaves are numbered in order from `leaves`.
fn pieces(elements: &[Element], around: Style, in_item: bool, leaves: &mut usize) -> Vec<Piece> {
    let mut out = Vec::new();
    for (i, element) in elements.iter().enumerate() {
        // A list item's first text, when it is its bullet or number, is a marker the editor draws.
        let marker = in_item && i == 0 && is_marker(&text_of(element));
        match &element.content {
            Content::Text(leaf) => {
                if leaf.text.is_empty() {
                    continue;
                }
                let mut piece = Piece::Run { text: leaf.text.clone(), object: *leaves, offset: leaf.offset };
                *leaves += 1;
                if marker {
                    out.push(Piece::Object(Object {
                        tag: "::marker".into(),
                        pieces: vec![piece],
                        ..Object::default()
                    }));
                    continue;
                }
                let own = leaf.style;
                for (on, tag) in [
                    (own.strike && !around.strike, "s"),
                    (own.italic && !around.italic, "em"),
                    (own.bold && !around.bold, "strong"),
                    (own.code && !around.code, "code"),
                ] {
                    if on {
                        piece = Piece::Object(Object { tag: tag.into(), pieces: vec![piece], ..Object::default() });
                    }
                }
                out.push(piece);
            }
            Content::Children(children) => {
                let (mut tag, block, gives) = tag(element);
                let mut inside = around.with(gives);
                if tag == "div" && all_code(element) {
                    tag = "pre";
                    inside.code = true;
                } else if tag == "div" && children.iter().all(|child| !holds_blocks(child)) {
                    // Chromium names a <p> a group, as it does a <div>. One that holds only text is a
                    // paragraph, and pastes as one into every editor: a <div> doesn't, and an empty
                    // one is dropped.
                    tag = "p";
                }
                if marker {
                    tag = "::marker";
                }
                let pieces = pieces(children, inside, tag == "li", leaves);
                if pieces.is_empty() {
                    continue;
                }
                out.push(Piece::Object(Object {
                    tag: tag.into(),
                    block: block && !marker,
                    href: element.href.clone().filter(|_| tag == "a"),
                    marker: None,
                    pieces,
                }));
            }
        }
    }
    out
}

/// The selection's formatting, from the elements walked inside it, when their text is `selected`,
/// UI Automation's text of the selection. The text may end with line breaks the elements don't
/// hold: the end of the last paragraph. Each leaf is numbered, in order, as the object its runs are
/// in.
pub fn rich(selected: &str, elements: &[Element]) -> Option<Rich> {
    let read = rich_of(elements);
    let same = |read: &Rich| read.text == selected || selected.trim_end_matches(['\r', '\n']) == read.text;
    let read = if same(&read) { read } else { Some(empty_lines_shared(read)).filter(same)? };
    (!read.text.is_empty()).then_some(read)
}

/// The text and formatting `elements` read as, put together as on the other systems, where an
/// empty paragraph is a line of its own.
pub fn rich_of(elements: &[Element]) -> Rich {
    rich::assemble(&pieces(elements, Style::default(), false, &mut 0))
}

/// An interrupted walk says nothing about whether the selection is plain. Keep the original
/// intact, just as when known formatting can't be matched to the selection.
pub fn read_walk(selected: &str, elements: Option<&[Element]>) -> (Option<Rich>, bool) {
    elements.map_or((None, true), |elements| read(selected, elements))
}

/// The selection's formatting, as [`rich`] reads it, and, when the elements don't read as
/// `selected`, whether they hold formatting all the same (headings, lists, quotes, code, links,
/// bold, italics, line breaks), which a paste of plain paragraphs would lose.
fn read(selected: &str, elements: &[Element]) -> (Option<Rich>, bool) {
    let read = rich(selected, elements);
    let unread = read.is_none() && {
        let anyway = rich_of(elements);
        anyway.root.formatted(&anyway.text)
    };
    (read, unread)
}

/// `read` as Chromium's UI Automation text holds it. An empty paragraph there is only its line
/// break, which is also the break between the blocks around it: "too.", an empty paragraph and a
/// list read as "too.\n• Apples", where [`rich::assemble`] makes "too.\n\n• Apples". So one line
/// break goes from each place that holds empty paragraphs between two blocks, and the empty
/// paragraphs stay in the tree, so a fix written as HTML keeps them.
pub fn empty_lines_shared(mut read: Rich) -> Rich {
    fn empty_blocks(node: &rich::Node, out: &mut Vec<usize>) {
        if matches!(node.kind, rich::Kind::Paragraph | rich::Kind::Block)
            && node.start == node.end
            && node.children.is_empty()
        {
            out.push(node.start);
        }
        node.children.iter().for_each(|child| empty_blocks(child, out));
    }
    fn shift(node: &mut rich::Node, at: usize) {
        node.start -= usize::from(node.start > at);
        node.end -= usize::from(node.end > at);
        node.children.iter_mut().for_each(|child| shift(child, at));
    }
    let mut empty = Vec::new();
    empty_blocks(&read.root, &mut empty);
    empty.sort_unstable();
    empty.dedup();
    let mut chars: Vec<char> = read.text.chars().collect();
    // Empty paragraphs in a row sit one character apart, each after its own line break: the line
    // break after the last of them is the one that goes.
    let last_of_each = empty.iter().enumerate().filter(|(i, at)| empty.get(i + 1) != Some(&(**at + 1)));
    let gone: Vec<usize> = last_of_each
        .map(|(_, at)| *at)
        .filter(|&at| at > 0 && chars.get(at - 1) == Some(&'\n') && chars.get(at) == Some(&'\n'))
        .collect();
    for &at in gone.iter().rev() {
        chars.remove(at);
        shift(&mut read.root, at);
        for run in &mut read.runs {
            run.start -= usize::from(run.start > at);
            run.end -= usize::from(run.end > at);
        }
    }
    read.text = chars.into_iter().collect();
    read
}

#[cfg(test)]
/// The smoke test's steps document (tests/ui/composers) in an editable div, as Edge's UI Automation
/// reports it with all of it selected: the selection's text, and the elements. Each paragraph is a
/// group; the empty paragraph holds a line break, which in the text is also the one line break
/// between the paragraph before it and the list.
pub fn edge_steps_document() -> (&'static str, Vec<Element>) {
    const GROUP: i32 = 50026;
    let styled = |text: &str, style: Style| Element {
        control_type: TEXT,
        content: Content::Text(Leaf { text: text.into(), offset: 0, style }),
        ..Element::default()
    };
    let text = |text: &str| styled(text, Style::default());
    let named = |control_type: i32, localized: &str, children: Vec<Element>| Element {
        control_type,
        localized: localized.into(),
        content: Content::Children(children),
        ..Element::default()
    };
    let group = |children: Vec<Element>| named(GROUP, "group", children);
    let item = |marker: &str, children: Vec<Element>| {
        named(LIST_ITEM, "list item", std::iter::once(text(marker)).chain(children).collect())
    };
    let code = Style { code: true, ..Style::default() };
    let elements = vec![
        Element {
            heading: Some(3),
            ..named(TEXT, "heading", vec![styled("Weekly notes", Style { bold: true, ..Style::default() })])
        },
        group(vec![
            text("We fixed teh "),
            named(TEXT, "strong", vec![styled("bold", Style { bold: true, ..Style::default() })]),
            text(" and "),
            named(TEXT, "emphasis", vec![styled("italic", Style { italic: true, ..Style::default() })]),
            text(" text and the "),
            Element { href: Some("https://example.com/notes".into()), ..named(HYPERLINK, "link", vec![text("notes")]) },
            text(" with "),
            named(TEXT, "code", vec![styled("make teh", code)]),
            text(" too."),
        ]),
        group(vec![text("\n")]),
        named(
            LIST,
            "list",
            vec![
                item("• ", vec![group(vec![text("Apples")])]),
                item(
                    "• ",
                    vec![
                        group(vec![text("Pears")]),
                        named(LIST, "list", vec![item("◦ ", vec![group(vec![text("Ripe ones")])])]),
                    ],
                ),
                item("• ", vec![group(vec![text("Plums")])]),
            ],
        ),
        named(
            LIST,
            "list",
            vec![
                item("1. ", vec![group(vec![text("First step")])]),
                item("2. ", vec![group(vec![text("Secend step")])]),
            ],
        ),
        named(GROUP, "blockquote", vec![group(vec![text("Quoted line with realy good news for teh team.")])]),
        group(vec![named(TEXT, "code", vec![styled("let teh = 1;", code)])]),
        group(vec![text("Line one"), text("\n"), text("Line two after a break.")]),
        group(vec![text("See you you soon.")]),
    ];
    let selected = "Weekly notes\nWe fixed teh bold and italic text and the notes with make teh too.\n• Apples\n• Pears\n\
                    ◦ Ripe ones\n• Plums\n1. First step\n2. Secend step\nQuoted line with realy good news for teh team.\n\
                    let teh = 1;\nLine one\nLine two after a break.\nSee you you soon.";
    (selected, elements)
}

#[cfg(test)]
mod tests {
    use super::*;
    use supereditr_core::rich::Kind;

    fn leaf(text: &str) -> Element {
        Element {
            control_type: TEXT,
            content: Content::Text(Leaf { text: text.into(), ..Leaf::default() }),
            ..Element::default()
        }
    }

    fn styled(text: &str, style: Style) -> Element {
        Element {
            control_type: TEXT,
            content: Content::Text(Leaf { text: text.into(), offset: 0, style }),
            ..Element::default()
        }
    }

    fn element(control_type: i32, role: &str, children: Vec<Element>) -> Element {
        Element { control_type, role: role.into(), content: Content::Children(children), ..Element::default() }
    }

    fn paragraph(children: Vec<Element>) -> Element {
        element(50026, "paragraph", children)
    }

    fn link(text: &str, href: &str) -> Element {
        Element { href: Some(href.into()), ..element(HYPERLINK, "link", vec![leaf(text)]) }
    }

    fn kinds(node: &rich::Node, out: &mut Vec<Kind>) {
        out.push(node.kind.clone());
        node.children.iter().for_each(|child| kinds(child, out));
    }

    fn all_kinds(read: &Rich) -> Vec<Kind> {
        let mut out = Vec::new();
        kinds(&read.root, &mut out);
        out
    }

    #[test]
    fn bold_a_link_and_a_list_are_read_as_the_other_systems_read_them() {
        let bold = Style { bold: true, ..Style::default() };
        let elements = vec![
            paragraph(vec![
                leaf("Their going "),
                styled("today", bold),
                leaf(". Read "),
                link("the notes", "https://example.com/notes"),
                leaf("."),
            ]),
            element(
                LIST,
                "list",
                vec![
                    element(LIST_ITEM, "listitem", vec![leaf("• "), leaf("Apples")]),
                    element(LIST_ITEM, "listitem", vec![leaf("• "), leaf("Pears")]),
                ],
            ),
        ];
        let text = "Their going today. Read the notes.\n• Apples\n• Pears";
        let read = rich(text, &elements).expect("the tree reads as the selection");
        assert_eq!(read.text, text);
        assert!(read.root.formatted(text));
        let kinds = all_kinds(&read);
        assert!(kinds.contains(&Kind::Bold));
        assert!(kinds.contains(&Kind::Link("https://example.com/notes".into())));
        assert!(kinds.contains(&Kind::List { ordered: false }));
        assert_eq!(kinds.iter().filter(|k| **k == Kind::Marker).count(), 2, "{kinds:?}");
        let html = rich::html(text, &read.root, "They’re going today. Read the notes.\n• Apples\n• Pears").unwrap();
        assert!(html.contains("<strong>today</strong>"), "{html}");
        assert!(html.contains("<a href=\"https://example.com/notes\">the notes</a>"), "{html}");
        assert!(html.contains("<ul><li>Apples</li><li>Pears</li></ul>"), "{html}");
    }

    #[test]
    fn each_leaf_is_an_object_its_runs_are_in_from_where_the_selection_starts_in_it() {
        let mut first = leaf("going to love ");
        if let Content::Text(leaf) = &mut first.content {
            leaf.offset = 6;
        }
        let read = rich(
            "going to love today",
            &[paragraph(vec![first, styled("today", Style { bold: true, ..Style::default() })])],
        );
        let runs = read.unwrap().runs;
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].start, runs[0].end, runs[0].object, runs[0].offset), (0, 14, 0, 6));
        assert_eq!((runs[1].start, runs[1].end, runs[1].object, runs[1].offset), (14, 19, 1, 0));
    }

    #[test]
    fn a_tree_that_doesnt_read_as_the_selection_isnt_used() {
        let elements = vec![paragraph(vec![leaf("Their going")]), paragraph(vec![leaf("See you soon.")])];
        assert!(rich("Their going\nSee you soon.", &elements).is_some());
        assert!(rich("Their going\n\nSee you soon.", &elements).is_none(), "a line break the tree doesn't hold");
        assert!(rich("Their going\nSee you soon.\n", &elements).is_some(), "the last paragraph's end");
        assert!(rich("", &[]).is_none());
    }

    #[test]
    fn a_heading_isnt_made_bold_and_text_drawn_bold_is() {
        let bold = Style { bold: true, ..Style::default() };
        let heading =
            Element { heading: heading_level(80053), ..element(TEXT, "heading", vec![styled("Weekly notes", bold)]) };
        let elements = vec![heading, paragraph(vec![leaf("We fixed "), styled("teh", bold)])];
        let read = rich("Weekly notes\nWe fixed teh", &elements).unwrap();
        let html = rich::html(&read.text, &read.root, "Weekly notes\nWe fixed the").unwrap();
        assert!(html.contains("<h3>Weekly notes</h3>"), "{html}");
        assert!(html.contains("<p>We fixed <strong>the</strong></p>"), "{html}");
    }

    #[test]
    fn an_element_the_tree_names_gives_its_formatting_once() {
        let bold = Style { bold: true, ..Style::default() };
        let elements = vec![paragraph(vec![leaf("Read "), element(TEXT, "strong", vec![styled("today", bold)])])];
        let read = rich("Read today", &elements).unwrap();
        assert_eq!(all_kinds(&read).iter().filter(|k| **k == Kind::Bold).count(), 1);
    }

    #[test]
    fn code_is_read_from_its_font_and_a_block_of_it_is_a_code_block() {
        let code = Style { code: true, ..Style::default() };
        let elements = vec![
            paragraph(vec![leaf("Run "), styled("make teh", code), leaf(" now.")]),
            element(50026, "group", vec![styled("let teh = 1;", code)]),
        ];
        let text = "Run make teh now.\nlet teh = 1;";
        let read = rich(text, &elements).unwrap();
        assert_eq!(read.root.code(), vec![(4, 12), (18, 30)]);
        assert!(all_kinds(&read).contains(&Kind::CodeBlock));
    }

    #[test]
    fn an_empty_paragraph_reads_as_edge_reads_it_and_stays_in_the_html() {
        let (selected, elements) = edge_steps_document();
        // Put together line by line, the empty paragraph is a line of its own; Edge's text holds
        // only its line break.
        assert!(rich_of(&elements).text.contains("too.\n\n• Apples"));
        let read = rich(selected, &elements).expect("the tree reads as Edge's text");
        assert_eq!(read.text, selected);
        assert!(read.root.formatted(selected));
        assert_eq!(read.root.code().len(), 2, "the inline code and the code block");
        let fixed = selected.replacen("teh bold", "the bold", 1).replace("Secend", "Second").replace("you you", "you");
        let html = rich::html(selected, &read.root, &fixed).unwrap();
        assert!(html.contains("<h3>Weekly notes</h3>"), "{html}");
        assert!(html.contains("with <code>make teh</code> too.</p><p><br></p><ul><li>"), "{html}");
        assert!(html.contains("<li><p>Pears</p><ul><li><p>Ripe ones</p></li></ul></li>"), "{html}");
        assert!(html.contains("<ol><li><p>First step</p></li><li><p>Second step</p></li></ol>"), "{html}");
        assert!(html.contains("<blockquote>"), "{html}");
        assert!(html.contains("<pre><code>let teh = 1;</code></pre>"), "{html}");
        assert!(
            html.contains("<blockquote><p>Quoted line with realy good news for teh team.</p></blockquote>"),
            "{html}"
        );
        assert!(html.contains("<p>Line one<br>Line two after a break.</p><p>See you soon.</p>"), "{html}");
        // Empty paragraphs in a row are read either way: each one a line break, or each one a line.
        let two = vec![
            paragraph(vec![leaf("Their going")]),
            paragraph(vec![leaf("\n")]),
            paragraph(vec![leaf("\n")]),
            paragraph(vec![leaf("See you.")]),
        ];
        assert!(rich("Their going\n\nSee you.", &two).is_some());
        assert!(rich("Their going\n\n\nSee you.", &two).is_some());
    }

    #[test]
    fn text_added_at_the_start_of_a_paragraph_after_an_empty_one_goes_in_that_paragraph() {
        // Edge's text is "A\nB": the empty paragraph and "B"'s share a place.
        let elements = vec![
            paragraph(vec![leaf("A")]),
            paragraph(vec![leaf("\n")]),
            paragraph(vec![styled("B", Style { bold: true, ..Style::default() })]),
        ];
        let read = rich("A\nB", &elements).expect("the tree reads as Edge's text");
        let html = rich::html("A\nB", &read.root, "A\nThe B").expect("HTML that holds the revision");
        assert!(html.ends_with("<p>A</p><p><br></p><p>The <strong>B</strong></p>"), "{html}");
    }

    #[test]
    fn interrupted_walk_does_not_allow_plain_text_replacement() {
        let (selected, _) = edge_steps_document();
        assert!(matches!(read_walk(selected, None), (None, true)));
        assert!(matches!(read_walk(selected, Some(&[])), (None, false)));
    }

    #[test]
    fn elements_that_dont_read_as_the_selection_say_whether_they_hold_formatting() {
        let (selected, elements) = edge_steps_document();
        assert!(matches!(read(selected, &elements), (Some(_), false)));
        assert!(matches!(read(&selected.replace("Plums", "Plum"), &elements), (None, true)));
        let plain = vec![paragraph(vec![leaf("Their going")]), paragraph(vec![leaf("See you.")])];
        assert!(matches!(read("Their going\nSee you soon.", &plain), (None, false)));
    }

    #[test]
    fn markers_are_bullets_and_numbers_only() {
        for marker in ["• ", "1. ", "12) ", "a. ", "- "] {
            assert!(is_marker(marker), "{marker:?}");
        }
        for text in ["Apples", "•", "Apples ", "1.5 kg", "e.g. "] {
            assert!(!is_marker(text), "{text:?}");
        }
    }

    #[test]
    fn properties_are_read_as_ui_automation_reports_them() {
        assert_eq!(heading_level(80051), Some(1));
        assert_eq!(heading_level(80050), None);
        assert_eq!(heading_level(0), None);
        assert!(bold(700) && bold(600) && !bold(400));
        assert!(monospace("Consolas") && monospace("ui-monospace, SFMono-Regular") && !monospace("Segoe UI"));
    }
}
