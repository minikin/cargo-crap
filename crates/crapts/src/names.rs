use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::fmt::Write as _;

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, AssignmentTarget, BindingPattern, ChainElement, Expression, JSXAttributeItem,
    JSXAttributeValue, JSXChild, JSXElement, LogicalExpression, MemberExpression,
    MethodDefinitionKind, PropertyKey, PropertyKind, SimpleAssignmentTarget,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{Kind, Token};
use oxc_span::{GetSpan, Span};
use oxc_str::{JSChar, JSStr};
use oxc_syntax::identifier::is_identifier_name;
use oxc_syntax::number::ToJsString;
use oxc_syntax::operator::AssignmentOperator;
use sha2::{Digest, Sha256};

pub(super) fn assign_ordinals<'a>(names: impl IntoIterator<Item = &'a mut String>) {
    let mut counts = HashMap::<&str, usize>::new();
    for name in names {
        if let Some(ordinal) = counts.get_mut(name.as_str()) {
            *ordinal += 1;
            write!(name, "#{ordinal}").unwrap();
        } else {
            counts.insert(name, 1);
        }
    }
}

// Scheme 1 pins General_Category=Cf to Unicode 16.0.0 across Rust toolchains.
fn is_format_control(ch: char) -> bool {
    matches!(u32::from(ch),
        0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2 |
        0x180e | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2064 | 0x2066..=0x206f |
        0xfeff | 0xfff9..=0xfffb | 0x110bd | 0x110cd | 0x13430..=0x1343f |
        0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a | 0xe0001 | 0xe0020..=0xe007f)
}

fn reserved(
    ch: char,
    quoted: bool,
) -> bool {
    matches!(
        ch,
        '%' | ':' | '/' | '\\' | '*' | '?' | '[' | ']' | '{' | '}' | '|' | '`'
            | '\0'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{a0}' | '\u{1680}'
            | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    ) || (quoted && ch == '"')
        || is_format_control(ch)
}

fn encode(
    points: impl Iterator<Item = JSChar>,
    quoted: bool,
) -> String {
    let mut result = String::new();
    for point in points {
        match point.to_char() {
            Some(ch) if reserved(ch, quoted) => {
                let mut buf = [0; 4];
                for byte in ch.encode_utf8(&mut buf).bytes() {
                    write!(result, "%{byte:02X}").unwrap();
                }
            },
            Some(ch) => result.push(ch),
            None => write!(result, "%u{:04X}", point.to_u32()).unwrap(),
        }
    }
    result
}

fn unquoted(value: &str) -> String {
    encode(JSStr::from(value).chars(), false)
}

fn quoted(value: JSStr<'_>) -> String {
    delimited(value, '"')
}

fn delimited(
    value: JSStr<'_>,
    open: char,
) -> String {
    let quoted = open == '"';
    let close = if quoted { '"' } else { ')' };
    let encoded = encode(value.chars(), quoted);
    if value.chars().nth(48).is_none() {
        return format!("{open}{encoded}{close}");
    }
    let prefix = encode(value.chars().take(40), quoted);
    let [a, b, c, d, ..]: [u8; 32] = Sha256::digest(encoded.as_bytes()).into();
    let suffix = u32::from_be_bytes([a, b, c, d]);
    format!("{open}{prefix}{close}~{suffix:08x}")
}

fn jsx_name(mut raw: &str) -> String {
    // Oxc keeps the source spelling in JSXIdentifier, even for a clean parse.
    let mut decoded = String::new();
    while let Some((prefix, escape)) = raw.split_once("\\u") {
        decoded.push_str(prefix);
        if let Some((ch, rest)) = jsx_unicode_escape(escape) {
            decoded.push(ch);
            raw = rest;
        } else {
            decoded.push_str("\\u");
            raw = escape;
        }
    }
    if decoded.is_empty() {
        return unquoted(raw);
    }
    decoded.push_str(raw);
    unquoted(&decoded)
}

fn jsx_unicode_escape(text: &str) -> Option<(char, &str)> {
    let (digits, rest) = if let Some(braced) = text.strip_prefix('{') {
        let end = braced.find(|ch: char| !ch.is_ascii_hexdigit())?;
        let (digits, suffix) = braced.split_at(end);
        (digits, suffix.strip_prefix('}')?)
    } else {
        let (digits, rest) = text.split_at_checked(4)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        (digits, rest)
    };
    Some((char::from_u32(u32::from_str_radix(digits, 16).ok()?)?, rest))
}

fn string_key(value: JSStr<'_>) -> String {
    let bare = value.as_str().is_some_and(|s| {
        // Radix-prefixed input loses its prefix in Number::toString, so a
        // canonical spelling check needs no hexadecimal, octal or binary parser.
        is_identifier_name(s) || s.parse::<f64>().is_ok_and(|v| v.to_js_string() == s)
    });
    if bare {
        encode(value.chars(), false)
    } else {
        quoted(value)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Source<'s> {
    pub(super) text: &'s str,
    pub(super) tokens: &'s [Token],
}

impl Source<'_> {
    fn computed_text(
        self,
        expr: &Expression<'_>,
    ) -> String {
        let span = expr.span();
        let first = self
            .tokens
            .partition_point(|token| token.start() < span.start);
        let last = self
            .tokens
            .partition_point(|token| token.start() < span.end);
        let mut embedded = EmbeddedExpressions::default();
        embedded.visit_expression(expr);
        let mut text = String::new();
        let mut previous_word = false;
        let mut skip_until = span.start;
        for token in &self.tokens[first..last] {
            if token.start() < skip_until {
                continue;
            }
            if let Some(&(end, label)) = embedded.by_start.get(&token.start()) {
                text.push_str(label);
                skip_until = end;
                previous_word = false;
            } else {
                let kind = token.kind();
                let word = kind.is_identifier_name()
                    || kind.is_number()
                    || kind == Kind::PrivateIdentifier;
                if word && previous_word {
                    text.push(' ');
                }
                text.push_str(token.span().source_text(self.text));
                previous_word = word;
            }
        }
        text
    }

    fn subscript(
        self,
        expr: &Expression<'_>,
    ) -> String {
        match expr {
            Expression::StringLiteral(s) => string_key(s.value),
            Expression::TemplateLiteral(t) if let Some(value) = t.single_quasi() => {
                string_key(value)
            },
            Expression::NumericLiteral(n) => n.value.to_js_string(),
            Expression::BigIntLiteral(n) => n.value.to_string(),
            _ => delimited(JSStr::from(self.computed_text(expr).as_str()), '('),
        }
    }
}

#[derive(Default)]
struct EmbeddedExpressions {
    by_start: HashMap<u32, (u32, &'static str)>,
}

impl<'a> Visit<'a> for EmbeddedExpressions {
    fn visit_object_property(
        &mut self,
        property: &oxc_ast::ast::ObjectProperty<'a>,
    ) {
        self.visit_property_key(&property.key);
        if property.method || property.kind != PropertyKind::Init {
            // Oxc models a method's parameter list and body as a function
            // expression, which this walks without the `<function>` label.
            walk::walk_expression(self, &property.value);
        } else {
            self.visit_expression(&property.value);
        }
    }

    fn visit_expression(
        &mut self,
        expr: &Expression<'a>,
    ) {
        let label = match expr {
            Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => {
                "<function>"
            },
            Expression::ClassExpression(_) => "<class>",
            _ => return walk::walk_expression(self, expr),
        };
        let span = expr.span();
        self.by_start.insert(span.start, (span.end, label));
    }

    crate::analyze::walk_wrapper_runs!('a);

    fn visit_logical_expression(
        &mut self,
        expr: &LogicalExpression<'a>,
    ) {
        crate::analyze::visit_logical_operands(expr, |child| self.visit_expression(child));
    }
}

fn member_chain(
    mut member: &MemberExpression<'_>,
    source: Source<'_>,
) -> String {
    let mut parts = Vec::new();
    loop {
        let key = match member {
            MemberExpression::StaticMemberExpression(n) => unquoted(n.property.name.as_str()),
            MemberExpression::ComputedMemberExpression(n) => source.subscript(&n.expression),
            MemberExpression::PrivateFieldExpression(n) => {
                format!("#{}", unquoted(n.field.name.as_str()))
            },
        };
        parts.push(key);
        let object = chain_value(member.object());
        if let Some(parent) = chain_member(object) {
            member = parent;
        } else {
            parts.extend(written_root(object));
            break;
        }
    }
    parts.reverse();
    parts.join(".")
}

fn written(
    expr: &Expression<'_>,
    source: Source<'_>,
) -> Option<String> {
    let expr = chain_value(expr);
    match chain_member(expr) {
        Some(member) => Some(member_chain(member, source)),
        None => written_root(expr),
    }
}

fn chain_value<'b, 'a>(mut expr: &'b Expression<'a>) -> &'b Expression<'a> {
    loop {
        expr = direct_value(expr);
        if let Expression::ChainExpression(chain) = expr
            && let ChainElement::TSNonNullExpression(assertion) = &chain.expression
        {
            expr = &assertion.expression;
        } else {
            return expr;
        }
    }
}

fn chain_member<'b, 'a>(expr: &'b Expression<'a>) -> Option<&'b MemberExpression<'a>> {
    match expr {
        Expression::ChainExpression(chain) => chain.expression.as_member_expression(),
        _ => expr.as_member_expression(),
    }
}

fn written_root(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::Identifier(id) => Some(unquoted(id.name.as_str())),
        Expression::ThisExpression(_) => Some("this".into()),
        Expression::Super(_) => Some("super".into()),
        _ => None,
    }
}

fn call_name(
    callee: Option<&str>,
    first: Option<&Expression<'_>>,
    prefix: &str,
) -> String {
    let label = match first {
        Some(Expression::StringLiteral(s)) => quoted(s.value),
        Some(Expression::TemplateLiteral(t)) => t.single_quasi().map_or_default(quoted),
        Some(Expression::NumericLiteral(n)) => n.value.to_js_string(),
        _ => String::new(),
    };
    let name = callee.unwrap_or("<call>");
    format!("{prefix}{name}({label})")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Unit {
    FunctionDeclaration,
    ClassDeclaration,
    FunctionExpression,
    ClassExpression,
}

#[derive(Clone, Copy)]
enum SiteKind {
    Binding,
    Role,
    Placeholder,
}

struct Site {
    label: String,
    kind: SiteKind,
    targets: Targets,
}

enum Targets {
    One(Target),
    Siblings(Siblings<Target>),
    /// A JSX element's attributes, whose site label is the element's tag.
    /// One site for all of them keeps the sites a frame classifies
    /// independent of the attribute count, and the tag is stored once
    /// rather than in every attribute's label.
    Attributes(Siblings<Attribute>),
}

struct Target {
    scope: Span,
    direct: Span,
}

impl Target {
    fn expression(expr: &Expression<'_>) -> Self {
        Self {
            scope: expr.span(),
            direct: direct_value(expr).span(),
        }
    }

    /// Whether the scope can hold some span that lies within `outer`.
    fn meets(
        &self,
        outer: Span,
    ) -> bool {
        self.scope.start <= outer.end && outer.start <= self.scope.end
    }
}

struct Attribute {
    target: Target,
    name: String,
}

trait Sibling {
    fn target(&self) -> &Target;
}

impl Sibling for Target {
    fn target(&self) -> &Target {
        self
    }
}

impl Sibling for Attribute {
    fn target(&self) -> &Target {
        &self.target
    }
}

/// Targets in source order, which is also the order the walk reaches them.
/// The cursor keeps the last sibling a lookup found, so a run of lookups in
/// source order checks one or two siblings each instead of searching.
struct Siblings<T> {
    items: Vec<T>,
    cursor: Cell<usize>,
}

impl<T: Sibling> Siblings<T> {
    fn new(items: Vec<T>) -> Self {
        Self {
            items,
            cursor: Cell::new(0),
        }
    }

    fn start(
        &self,
        index: usize,
    ) -> u32 {
        #[cfg(test)]
        site_checks::count();
        self.items[index].target().scope.start
    }

    /// The last sibling that starts at or before `start`, the only one a
    /// span starting there can lie in.
    #[inline]
    fn nearest(
        &self,
        start: u32,
    ) -> Option<usize> {
        let cursor = self.cursor.get();
        let len = self.items.len();
        if cursor >= len {
            return None;
        }
        let found = if start < self.start(cursor) {
            self.search(0..cursor, start)
        } else if cursor + 1 == len || start < self.start(cursor + 1) {
            Some(cursor)
        } else if cursor + 2 == len || start < self.start(cursor + 2) {
            Some(cursor + 1)
        } else {
            self.search(cursor + 2..len, start)
        }?;
        self.cursor.set(found);
        Some(found)
    }

    /// The last sibling in `range` that starts at or before `start`, or the
    /// one before `range` when none does.
    fn search(
        &self,
        range: std::ops::Range<usize>,
        start: u32,
    ) -> Option<usize> {
        let before = self.items[range.clone()].partition_point(|item| {
            #[cfg(test)]
            site_checks::count();
            item.target().scope.start <= start
        });
        (range.start + before).checked_sub(1)
    }

    fn enclosing(
        &self,
        span: Span,
    ) -> Option<&T> {
        self.items.get(self.nearest(span.start)?)
    }

    /// Whether some span within `outer` could find a sibling: the one tried
    /// for `outer` itself, or one that starts inside `outer`.
    fn reaches(
        &self,
        outer: Span,
    ) -> bool {
        let next = match self.nearest(outer.start) {
            Some(i) if self.items[i].target().meets(outer) => return true,
            Some(i) => i + 1,
            None => 0,
        };
        next < self.items.len() && self.start(next) <= outer.end
    }
}

/// A site's label as `resolve` writes it. An attribute's label is formatted
/// only when it becomes part of a name.
#[derive(Clone, Copy)]
enum Label<'s> {
    Text(&'s str),
    Attribute { tag: &'s str, name: &'s str },
}

impl Label<'_> {
    fn write_to(
        self,
        out: &mut String,
    ) {
        match self {
            Self::Text(text) => out.push_str(text),
            Self::Attribute { tag, name } => {
                out.extend(["<", tag, " ", name, ">"]);
            },
        }
    }
}

impl Site {
    fn enclosing(
        &self,
        span: Span,
    ) -> Option<(&Target, Label<'_>)> {
        let (target, label) = match &self.targets {
            Targets::One(target) => (target, Label::Text(&self.label)),
            Targets::Siblings(siblings) => (siblings.enclosing(span)?, Label::Text(&self.label)),
            Targets::Attributes(attributes) => {
                let attribute = attributes.enclosing(span)?;
                let label = Label::Attribute {
                    tag: &self.label,
                    name: &attribute.name,
                };
                (&attribute.target, label)
            },
        };
        target
            .scope
            .contains_inclusive(span)
            .then_some((target, label))
    }

    /// Whether some span within `outer` could find a target of this site.
    fn reaches(
        &self,
        outer: Span,
    ) -> bool {
        match &self.targets {
            Targets::One(target) => target.meets(outer),
            Targets::Siblings(siblings) => siblings.reaches(outer),
            Targets::Attributes(attributes) => attributes.reaches(outer),
        }
    }

    /// The direct value of a placeholder, the only span it can name.
    fn placeholder(&self) -> Option<Span> {
        match (self.kind, &self.targets) {
            (SiteKind::Placeholder, Targets::One(target)) => Some(target.direct),
            _ => None,
        }
    }

    fn expression(
        kind: SiteKind,
        label: String,
        value: &Expression<'_>,
    ) -> Self {
        Self {
            label,
            kind,
            targets: Targets::One(Target::expression(value)),
        }
    }

    fn binding(
        label: String,
        direct: Span,
        scope: Span,
    ) -> Self {
        Self {
            label,
            kind: SiteKind::Binding,
            targets: Targets::One(Target { scope, direct }),
        }
    }
}

// Oxc also unwraps instantiation expressions in get_inner_expression.
// Scheme 1 treats type arguments on a value as an intervening expression.
pub(super) fn direct_value<'b, 'a>(mut value: &'b Expression<'a>) -> &'b Expression<'a> {
    loop {
        value = match value {
            Expression::ParenthesizedExpression(n) => &n.expression,
            Expression::TSAsExpression(n) => &n.expression,
            Expression::TSSatisfiesExpression(n) => &n.expression,
            Expression::TSTypeAssertion(n) => &n.expression,
            Expression::TSNonNullExpression(n) => &n.expression,
            _ => return value,
        };
    }
}

/// The open naming sites, and for each entered node the sites that can still
/// name something inside it. A site whose targets all lie outside a node can
/// name nothing inside it, so `resolve` reads only the sites its innermost
/// node kept, rather than every site open around it.
#[derive(Default)]
pub(super) struct Names {
    enclosing: String,
    sites: Vec<Site>,
    frames: Vec<Frame>,
    links: Vec<Link>,
    pending: Vec<usize>,
    placeholders: HashMap<Span, Vec<usize>>,
    /// A buffer `resolve` reuses to merge placeholders into a frame's sites.
    scratch: Cell<Vec<usize>>,
}

struct Frame {
    span: Span,
    first_site: usize,
    links_len: usize,
    /// Where this frame's run of `pending` starts. Its sites have a target
    /// that meets the node without holding it.
    pending_start: usize,
    /// The last link of a chain through `links` of the sites with a target
    /// that holds the node, and so every span inside it. A child shares its
    /// parent's chain rather than copying it.
    head: Option<usize>,
    /// The chain and the pending run in the order the sites opened, built
    /// by the first name resolved in the frame. Neither changes while the
    /// frame is innermost, which is the only time `resolve` reads it.
    sites: OnceCell<Box<[usize]>>,
}

struct Link {
    site: usize,
    next: Option<usize>,
}

impl Names {
    #[cfg(test)]
    pub(super) fn retained_frames(&self) -> (usize, usize) {
        (self.frames.len(), self.sites.len())
    }

    pub(super) fn enclosing(name: String) -> Self {
        Self {
            enclosing: name,
            ..Self::default()
        }
    }

    pub(super) fn resolve(
        &self,
        span: Span,
        declared: Option<&str>,
        unit: Unit,
    ) -> String {
        let name = match self.frames.last() {
            Some(frame) if frame.span.contains_inclusive(span) => {
                let sites = frame.sites.get_or_init(|| self.frame_sites(frame));
                match self.placeholders.get(&span) {
                    Some(placeholders) => {
                        let mut merged = self.scratch.take();
                        merged.clear();
                        merge(&mut merged, sites, placeholders);
                        let name = self.name_from(&merged, span, declared, unit);
                        self.scratch.set(merged);
                        name
                    },
                    None => self.name_from(sites, span, declared, unit),
                }
            },
            _ => self.name(self.sites.iter(), span, declared, unit),
        };
        #[cfg(test)]
        if site_checks::cross_checking() {
            let scanned = self.name(self.sites.iter(), span, declared, unit);
            assert_eq!(name, scanned, "{span:?}");
            site_checks::cross_checked_one();
        }
        name
    }

    fn name_from(
        &self,
        sites: &[usize],
        span: Span,
        declared: Option<&str>,
        unit: Unit,
    ) -> String {
        self.name(sites.iter().map(|&i| &self.sites[i]), span, declared, unit)
    }

    /// The sites of a frame's chain and pending run in the order they opened.
    fn frame_sites(
        &self,
        frame: &Frame,
    ) -> Box<[usize]> {
        let mut chain = Vec::new();
        let mut link = frame.head;
        while let Some(at) = link {
            chain.push(self.links[at].site);
            link = self.links[at].next;
        }
        // A frame links its sites after its parent's, so the chain usually
        // runs newest first. A site whose deep target only holds a later
        // node can link after a newer one, which a sort puts back in place.
        chain.reverse();
        if !chain.is_sorted() {
            chain.sort_unstable();
        }
        let mut sites = Vec::with_capacity(chain.len());
        merge(&mut sites, &chain, &self.pending[frame.pending_start..]);
        sites.into_boxed_slice()
    }

    fn name<'s>(
        &'s self,
        sites: impl Iterator<Item = &'s Site>,
        span: Span,
        declared: Option<&str>,
        unit: Unit,
    ) -> String {
        let mut parts = Joined::default();
        if !self.enclosing.is_empty() {
            parts.push(Label::Text(&self.enclosing));
        }
        let encoded_name = declared.map(unquoted);
        let mut own = encoded_name.as_deref().map(Label::Text);
        for site in sites {
            #[cfg(test)]
            site_checks::count();
            let Some((target, label)) = site.enclosing(span) else {
                continue;
            };
            let direct = target.direct == span;
            match (site.kind, direct) {
                (SiteKind::Binding, true) => {
                    if !matches!(unit, Unit::FunctionDeclaration | Unit::ClassDeclaration)
                        || declared.is_none()
                    {
                        own = Some(label);
                    }
                },
                (SiteKind::Role, true) if declared.is_none() => own = Some(label),
                (SiteKind::Placeholder, true)
                    if unit == Unit::FunctionExpression && declared.is_none() =>
                {
                    own = Some(label);
                },
                (SiteKind::Placeholder, _) => {},
                _ => parts.push(label),
            }
        }
        parts.push(own.unwrap_or(Label::Text(match unit {
            Unit::ClassExpression | Unit::ClassDeclaration => "<class>",
            Unit::FunctionExpression | Unit::FunctionDeclaration => "<anonymous>",
        })));
        parts.text
    }

    pub(super) fn enter(
        &mut self,
        node: AstKind<'_>,
        source: Source<'_>,
    ) {
        let first = self.sites.len();
        if let Some(site) = binding(node, source) {
            self.push(site);
        }
        match node {
            AstKind::CallExpression(n) => self.call(&n.callee, &n.arguments, "", source),
            AstKind::NewExpression(n) => self.call(&n.callee, &n.arguments, "new ", source),
            AstKind::ImportExpression(n) => self.role(
                call_name(None, Some(&n.source), ""),
                std::iter::once(&n.source)
                    .chain(&n.options)
                    .map(Target::expression),
            ),
            AstKind::TaggedTemplateExpression(n) => {
                self.role(
                    call_name(written(&n.tag, source).as_deref(), None, ""),
                    n.quasi.expressions.iter().map(Target::expression),
                );
            },
            AstKind::ReturnStatement(n) => self.return_value(n.argument.as_ref()),
            AstKind::ArrowFunctionExpression(n) => self.return_value(n.body.as_expression()),
            AstKind::JSXElement(n) => self.jsx(n),
            AstKind::JSXFragment(n) => self.children("Fragment", &n.children),
            _ => {},
        }
        self.open(node.span(), first);
    }

    pub(super) fn leave(&mut self) {
        let frame = self.frames.pop().expect("balanced Oxc visitor");
        self.release_sites(frame.first_site);
        self.links.truncate(frame.links_len);
        self.pending.truncate(frame.pending_start);
    }

    fn release_sites(
        &mut self,
        first: usize,
    ) {
        let placeholders = &mut self.placeholders;
        for direct in self
            .sites
            .drain(first..)
            .filter_map(|site| site.placeholder())
        {
            release(placeholders, direct);
        }
    }

    fn push(
        &mut self,
        site: Site,
    ) {
        if let Some(direct) = site.placeholder() {
            self.placeholders
                .entry(direct)
                .or_default()
                .push(self.sites.len());
        }
        self.sites.push(site);
    }

    /// Opens the frame of a node at `span` whose own sites start at `first`.
    /// A node inside its parent classifies only the parent's pending sites,
    /// and any other node classifies every open site.
    fn open(
        &mut self,
        span: Span,
        first: usize,
    ) {
        let mut frame = Frame {
            span,
            first_site: first,
            links_len: self.links.len(),
            pending_start: self.pending.len(),
            head: None,
            sites: OnceCell::new(),
        };
        match self.frames.last() {
            Some(parent) if parent.span.contains_inclusive(span) => {
                frame.head = parent.head;
                for at in parent.pending_start..frame.pending_start {
                    self.classify(self.pending[at], &mut frame);
                }
            },
            _ => {
                for site in 0..first {
                    self.classify(site, &mut frame);
                }
            },
        }
        for site in first..self.sites.len() {
            self.classify(site, &mut frame);
        }
        self.frames.push(frame);
    }

    /// Placeholders name only their direct value, which `resolve` looks up
    /// by span, so no frame keeps them.
    fn classify(
        &mut self,
        index: usize,
        frame: &mut Frame,
    ) {
        #[cfg(test)]
        site_checks::count();
        let site = &self.sites[index];
        if site.placeholder().is_some() {
            return;
        }
        if site.enclosing(frame.span).is_some() {
            self.links.push(Link {
                site: index,
                next: frame.head,
            });
            frame.head = Some(self.links.len() - 1);
        } else if site.reaches(frame.span) {
            self.pending.push(index);
        }
    }

    fn return_value(
        &mut self,
        value: Option<&Expression<'_>>,
    ) {
        if let Some(value) = value {
            self.push(Site::expression(
                SiteKind::Placeholder,
                "<return>".into(),
                value,
            ));
        }
    }

    fn call(
        &mut self,
        callee: &Expression<'_>,
        arguments: &[Argument<'_>],
        prefix: &str,
        source: Source<'_>,
    ) {
        self.push(Site::expression(
            SiteKind::Placeholder,
            "<iife>".into(),
            callee,
        ));
        let first = arguments.first().and_then(Argument::as_expression);
        self.role(
            call_name(written(callee, source).as_deref(), first, prefix),
            arguments.iter().map(|arg| {
                let scope = arg.span();
                let direct = arg
                    .as_expression()
                    .map_or(scope, |expr| direct_value(expr).span());
                Target { scope, direct }
            }),
        );
    }

    fn role(
        &mut self,
        label: String,
        targets: impl Iterator<Item = Target>,
    ) {
        self.push(Site {
            label,
            kind: SiteKind::Role,
            targets: Targets::Siblings(Siblings::new(targets.collect())),
        });
    }

    fn jsx(
        &mut self,
        element: &JSXElement<'_>,
    ) {
        let opening = &element.opening_element;
        let tag = jsx_name(&opening.name.to_string());
        if let Some(site) = attribute_roles(&tag, &opening.attributes) {
            self.push(site);
        }
        self.children(&tag, &element.children);
    }

    fn children(
        &mut self,
        tag: &str,
        children: &[JSXChild<'_>],
    ) {
        self.role(
            format!("<{tag} children>"),
            children.iter().filter_map(|child| match child {
                JSXChild::ExpressionContainer(container) => {
                    container.expression.as_expression().map(Target::expression)
                },
                JSXChild::Spread(spread) => Some(Target::expression(&spread.expression)),
                _ => None,
            }),
        );
    }
}

/// Sites leave in the reverse of the order they entered, so the placeholder
/// leaving is the last one registered at its span.
fn release(
    placeholders: &mut HashMap<Span, Vec<usize>>,
    direct: Span,
) {
    let sites = placeholders
        .get_mut(&direct)
        .expect("each placeholder is registered when pushed");
    sites.pop();
    if sites.is_empty() {
        placeholders.remove(&direct);
    }
}

/// One role site for every attribute of an element that can hold a function.
fn attribute_roles(
    tag: &str,
    attributes: &[JSXAttributeItem<'_>],
) -> Option<Site> {
    let mut roles = Vec::new();
    for item in attributes {
        if let JSXAttributeItem::Attribute(attr) = item
            && let Some(target) = attr.value.as_ref().and_then(attribute_target)
        {
            let name = match &attr.name {
                oxc_ast::ast::JSXAttributeName::Identifier(id) => jsx_name(id.name.as_str()),
                oxc_ast::ast::JSXAttributeName::NamespacedName(name) => jsx_name(&name.to_string()),
            };
            roles.push(Attribute { target, name });
        }
    }
    (!roles.is_empty()).then(|| Site {
        kind: SiteKind::Role,
        label: tag.to_owned(),
        targets: Targets::Attributes(Siblings::new(roles)),
    })
}

/// Merges two ascending runs into one ascending sequence.
fn merge(
    out: &mut Vec<usize>,
    mut left: &[usize],
    mut right: &[usize],
) {
    while let (Some(&l), Some(&r)) = (left.first(), right.first()) {
        if l < r {
            out.push(l);
            left = &left[1..];
        } else {
            out.push(r);
            right = &right[1..];
        }
    }
    out.extend_from_slice(left);
    out.extend_from_slice(right);
}

/// A name written part by part. Parts only ever join at the end, so they
/// go straight into the text rather than through a list.
#[derive(Default)]
struct Joined {
    text: String,
    parts: usize,
}

impl Joined {
    fn push(
        &mut self,
        label: Label<'_>,
    ) {
        if self.parts > 0 {
            self.text.push_str("::");
        }
        self.parts += 1;
        label.write_to(&mut self.text);
    }
}

fn attribute_target(value: &JSXAttributeValue<'_>) -> Option<Target> {
    match value {
        JSXAttributeValue::ExpressionContainer(n) => {
            n.expression.as_expression().map(Target::expression)
        },
        JSXAttributeValue::Element(_) | JSXAttributeValue::Fragment(_) => Some(Target {
            scope: value.span(),
            direct: value.span(),
        }),
        JSXAttributeValue::StringLiteral(_) => None,
    }
}

fn local(
    pattern: &BindingPattern<'_>,
    value: Option<&Expression<'_>>,
) -> Option<Site> {
    Some(Site::expression(
        SiteKind::Binding,
        unquoted(pattern.get_identifier_name()?.as_str()),
        value?,
    ))
}

fn binding(
    node: AstKind<'_>,
    source: Source<'_>,
) -> Option<Site> {
    match node {
        AstKind::VariableDeclarator(n) => local(&n.id, n.init.as_ref()),
        AstKind::FormalParameter(n) => local(&n.pattern, n.initializer.as_deref()),
        AstKind::AssignmentPattern(n) => local(&n.left, Some(&n.right)),
        AstKind::AssignmentExpression(n)
            if n.operator == AssignmentOperator::Assign || n.operator.is_logical() =>
        {
            assignment(&n.left, &n.right, source)
        },
        AstKind::AssignmentTargetWithDefault(n) => assignment(&n.binding, &n.init, source),
        AstKind::AssignmentTargetPropertyProperty(n) => {
            let scope = n.binding.span();
            Some(Site::binding(member_key(&n.name, source), scope, scope))
        },
        AstKind::ExportDefaultDeclaration(n) => {
            let direct = n
                .declaration
                .as_expression()
                .map_or_else(|| n.declaration.span(), |expr| direct_value(expr).span());
            Some(Site::binding("default".into(), direct, n.span))
        },
        AstKind::TSExportAssignment(n) => Some(Site::expression(
            SiteKind::Binding,
            "module.exports".into(),
            &n.expression,
        )),
        AstKind::TSNamespaceDeclaration(n) => {
            Some(Site::binding(unquoted(n.id.name.as_str()), n.span, n.span))
        },
        AstKind::TSExternalModuleDeclaration(n) => {
            Some(Site::binding(quoted(n.id.value), n.span, n.span))
        },
        AstKind::TSGlobalDeclaration(n) => Some(Site::binding("global".into(), n.span, n.span)),
        _ => member_binding(node, source),
    }
}

fn assignment(
    target: &AssignmentTarget<'_>,
    value: &Expression<'_>,
    source: Source<'_>,
) -> Option<Site> {
    let target = target.as_simple_assignment_target()?;
    let label = match target {
        SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => unquoted(id.name.as_str()),
        _ if let Some(member) = target.as_member_expression() => member_chain(member, source),
        _ => written(target.get_expression()?, source)?,
    };
    Some(Site::expression(SiteKind::Binding, label, value))
}

fn object_member_target(n: &oxc_ast::ast::ObjectProperty<'_>) -> (Target, &'static str) {
    let (scope, marker) = match n.kind {
        PropertyKind::Get => (n.span, "get "),
        PropertyKind::Set => (n.span, "set "),
        PropertyKind::Init if n.method => (n.span, ""),
        PropertyKind::Init => (n.value.span(), ""),
    };
    (
        Target {
            direct: direct_value(&n.value).span(),
            scope,
        },
        marker,
    )
}

fn member_binding(
    node: AstKind<'_>,
    source: Source<'_>,
) -> Option<Site> {
    let (key, target, is_static, marker) = match node {
        AstKind::ObjectProperty(n) => {
            let (target, marker) = object_member_target(n);
            (&n.key, target, false, marker)
        },
        AstKind::MethodDefinition(n) => {
            let marker = match n.kind {
                MethodDefinitionKind::Get => "get ",
                MethodDefinitionKind::Set => "set ",
                _ => "",
            };
            (
                &n.key,
                Target {
                    direct: n.value.span,
                    scope: n.span,
                },
                n.r#static,
                marker,
            )
        },
        AstKind::PropertyDefinition(n) => (
            &n.key,
            Target::expression(n.value.as_ref()?),
            n.r#static,
            "",
        ),
        AstKind::AccessorProperty(n) => (
            &n.key,
            Target::expression(n.value.as_ref()?),
            n.r#static,
            "",
        ),
        _ => return None,
    };
    let prefix = if is_static { "static " } else { "" };
    let key = member_key(key, source);
    Some(Site::binding(
        format!("{prefix}{marker}{key}"),
        target.direct,
        target.scope,
    ))
}

fn member_key(
    key: &PropertyKey<'_>,
    source: Source<'_>,
) -> String {
    match key {
        PropertyKey::StaticIdentifier(id) => unquoted(id.name.as_str()),
        PropertyKey::PrivateIdentifier(id) => format!("#{}", unquoted(id.name.as_str())),
        _ => source.subscript(key.to_expression()),
    }
}

/// How many naming sites this thread examined, so that a test can bound the
/// work naming does without timing it, and whether each name should also be
/// checked against a scan of every open site.
#[cfg(test)]
pub(crate) mod site_checks {
    use std::cell::Cell;

    thread_local! {
        static CHECKS: Cell<usize> = const { Cell::new(0) };
        static CROSS_CHECK: Cell<bool> = const { Cell::new(false) };
        static CROSS_CHECKED: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn cross_checking() -> bool {
        CROSS_CHECK.get()
    }

    pub(super) fn cross_checked_one() {
        CROSS_CHECKED.with(|n| n.set(n.get() + 1));
    }

    /// Runs `walk` with every resolved name compared to a full scan, and
    /// returns how many names it compared.
    pub(crate) fn cross_checked(walk: impl FnOnce()) -> usize {
        CROSS_CHECK.set(true);
        CROSS_CHECKED.set(0);
        walk();
        CROSS_CHECK.set(false);
        CROSS_CHECKED.get()
    }

    pub(crate) fn count() {
        CHECKS.with(|n| n.set(n.get() + 1));
    }

    /// Runs `walk` and returns how many sites it examined.
    pub(crate) fn during(walk: impl FnOnce()) -> usize {
        CHECKS.set(0);
        walk();
        CHECKS.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc_allocator::Allocator;
    use oxc_parser::Parser;
    use oxc_span::SourceType;

    #[test]
    fn ordinals_count_whole_stems() {
        let mut names = [
            "outer",
            "outer::fn",
            "other::fn",
            "outer",
            "outer::fn",
            "outer",
        ]
        .map(String::from);
        assign_ordinals(&mut names);
        assert_eq!(
            names,
            [
                "outer",
                "outer::fn",
                "other::fn",
                "outer#2",
                "outer::fn#2",
                "outer#3"
            ]
        );
    }

    #[test]
    fn member_keys_use_decoded_identifiers_and_ecmascript_literal_values() {
        for (input, expected) in [
            (r"n\u0061me", "name"),
            (r"#n\u0061me", "#name"),
            ("[0x2a]", "42"),
            ("[0x2an]", "42"),
            ("[1e-6]", "0.000001"),
            ("[5e-324]", "5e-324"),
            ("[1e400]", "Infinity"),
            ("[9007199254740993]", "9007199254740992"),
            ("[9007199254740993n]", "9007199254740993"),
            (r#"["a b"]"#, "\"a b\""),
        ] {
            let text = format!("class K {{ {input}() {{}} }}");
            let arena = Allocator::default();
            let parsed = Parser::new(&arena, &text, SourceType::ts())
                .with_config(oxc_parser::config::TokensParserConfig)
                .parse();
            assert!(
                parsed.diagnostics.is_empty(),
                "{input}: {:?}",
                parsed.diagnostics
            );
            let oxc_ast::ast::Statement::ClassDeclaration(class) = &parsed.program.body[0] else {
                panic!("expected a class");
            };
            let oxc_ast::ast::ClassElement::MethodDefinition(method) = &class.body.body[0] else {
                panic!("expected a method");
            };
            let src = Source {
                text: &text,
                tokens: &parsed.tokens,
            };
            assert_eq!(member_key(&method.key, src), expected, "{input}");
        }
    }

    #[test]
    fn bare_string_keys_require_an_identifier_or_canonical_number() {
        for (decoded, expected) in [
            ("", "\"\""),
            ("a-b", "\"a-b\""),
            ("class", "class"),
            ("$a", "$a"),
            ("℘", "℘"),
            ("e\u{301}", "e\u{301}"),
            ("a\u{200d}b", "a%E2%80%8Db"),
            ("01", "\"01\""),
            ("-0", "\"-0\""),
            ("0", "0"),
            ("1.0", "\"1.0\""),
            ("-0.125", "-0.125"),
            ("-Infinity", "-Infinity"),
            ("NaN", "NaN"),
            ("1e-7", "1e-7"),
            ("1e-07", "\"1e-07\""),
            ("100000000000000000000", "100000000000000000000"),
            ("1e+21", "1e+21"),
            ("1e21", "\"1e21\""),
            (" 42", "\" 42\""),
        ] {
            assert_eq!(string_key(JSStr::from(decoded)), expected, "{decoded:?}");
        }
    }

    fn computed(input: &str) -> String {
        let text = format!("const key = {input};");
        let arena = Allocator::default();
        let parsed = Parser::new(&arena, &text, SourceType::ts())
            .with_config(oxc_parser::config::TokensParserConfig)
            .parse();
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let oxc_ast::ast::Statement::VariableDeclaration(decl) = &parsed.program.body[0] else {
            panic!("expected a variable declaration");
        };
        let value = decl.declarations[0].init.as_ref().unwrap();
        Source {
            text: &text,
            tokens: &parsed.tokens,
        }
        .computed_text(value)
    }

    #[test]
    fn computed_words_and_substitutions_respect_lexer_boundaries() {
        for (input, expected) in [
            ("typeof /* trivia */ 0x2A", "typeof 0x2A"),
            ("typeof 'x'", "typeof'x'"),
            ("'x' in dict", "'x'in dict"),
            ("3n in table", "3n in table"),
            ("this.#key in table", "this.#key in table"),
            (
                "key(() => function () {}, class Local { m(){} })",
                "key(<function>,<class>)",
            ),
            ("typeof function named() {}", "typeof<function>"),
            ("function(){} as any", "<function>as any"),
            ("typeof function(){} as any", "typeof<function>as any"),
            ("{m(){return ()=>0}}", "{m(){return<function>}}"),
            ("{get v(){},set v(x){}}", "{get v(){},set v(x){}}"),
            ("{p:function(){}}", "{p:<function>}"),
            ("class X {}", "<class>"),
            ("(v) => v", "<function>"),
        ] {
            assert_eq!(computed(input), expected, "{input}");
        }
    }

    #[test]
    fn computed_text_visits_long_logical_chains_without_recursing() {
        let prefix = "x&&".repeat(30_000);
        assert_eq!(
            computed(&format!("{prefix}f(()=>1)")),
            format!("{prefix}f(<function>)")
        );
    }

    #[test]
    fn computed_text_visits_long_binary_chains_without_recursing() {
        for operand in ["x+", "x as number+", "x satisfies number+"] {
            let prefix = operand.repeat(30_000);
            assert_eq!(
                computed(&format!("{prefix}f(()=>1)")),
                format!("{prefix}f(<function>)"),
                "{operand}"
            );
        }
    }

    #[test]
    fn computed_text_visits_deep_wrapper_runs_without_recursing() {
        for run in crate::analyze::test_support::deep_wrapper_runs(100_000) {
            // Computed text keeps a space only between two word tokens.
            let text = run.replace("! ", "!").replace("> ", ">");
            assert_eq!(
                computed(&format!("f(()=>1){run}")),
                format!("f(<function>){}", text.trim_start()),
                "{}",
                &run[..run.len().min(40)]
            );
        }
    }

    #[test]
    fn computed_text_visits_deep_link_chains_without_recursing() {
        for chain in crate::analyze::test_support::deep_link_chains(100_000) {
            assert_eq!(
                computed(&format!("f(()=>1){chain}")),
                format!("f(<function>){chain}"),
                "{}",
                &chain[..chain.len().min(40)]
            );
        }
    }

    proptest::proptest! {
        #[test]
        fn delimited_names_use_code_point_lengths_and_full_content_hashes(
            units in proptest::collection::vec(proptest::prop_oneof![
                proptest::prelude::any::<u16>(),
                proptest::sample::select(vec![0x22, 0x2f, 0x25, 0xd800, 0xdfff, 0x200d]),
            ], 0..96)
        ) {
            let arena = &Allocator::default();
            let mut builder = oxc_str::JSStrBuilder::new_in(&arena);
            builder.push_utf16(&units);
            let value = builder.into_js_str();
            let count = char::decode_utf16(units.iter().copied()).count();
            for (open, close, quoted) in [('"', '"', true), ('(', ')', false)] {
                let full = encode(value.chars(), quoted);
                let expected = if count <= 48 {
                    format!("{open}{full}{close}")
                } else {
                    let digest = format!("{:x}", Sha256::digest(full.as_bytes()));
                    let prefix = encode(value.chars().take(40), quoted);
                    format!("{open}{prefix}{close}~{}", &digest[..8])
                };
                proptest::prop_assert_eq!(delimited(value, open), expected);
            }
        }

        #[test]
        fn inserting_trivia_between_key_tokens_preserves_computed_text(
            name in "v_[a-zA-Z0-9]{0,8}", value in proptest::prelude::any::<u16>(),
            gaps in proptest::collection::vec(0..5usize, 14),
        ) {
            let number = value.to_string();
            let tokens = ["(", &name, "instanceof", "Ctor", "?", &name, "[", &number, "]", ":", "f", "(", &name, ")", ")"];
            let trivia = [" ", "\t", "/*note*/", "//note\r\n", "\u{2028}"];
            let mut edited = String::from(tokens[0]);
            for (gap, token) in gaps.iter().zip(&tokens[1..]) {
                edited.push_str(trivia[*gap]);
                edited.push_str(token);
            }
            proptest::prop_assert_eq!(computed(&edited), computed(&tokens.join(" ")));
        }

        #[test]
        fn every_canonical_number_spelling_is_a_bare_string_key(bits in proptest::prelude::any::<u64>()) {
            let canonical = f64::from_bits(bits).to_js_string();
            proptest::prop_assert_eq!(string_key(JSStr::from(canonical.as_str())), canonical);
        }
    }

    #[test]
    fn shortened_labels_hash_the_full_quoted_encoding() {
        let prefix = "x".repeat(39);
        let value = format!("{prefix}/\"{}", "z".repeat(8));
        assert_eq!(
            quoted(JSStr::from(value.as_str())),
            format!("\"{prefix}%2F\"~b39dd6a2")
        );
        let at_limit = format!("{}{}", "x".repeat(40), "/".repeat(8));
        assert_eq!(
            quoted(JSStr::from(at_limit.as_str())),
            format!("\"{}{}\"", "x".repeat(40), "%2F".repeat(8))
        );
    }

    #[test]
    fn encode_reserved_code_points_before_joining_segments() {
        for (input, quoted, expected) in [
            (
                "%:/\\*?[]{}|\x60",
                false,
                "%25%3A%2F%5C%2A%3F%5B%5D%7B%7D%7C%60",
            ),
            ("\0\u{1f}\u{7f}\u{80}\u{9f}", false, "%00%1F%7F%C2%80%C2%9F"),
            (
                "\t \u{a0}\u{2028}\u{200d}",
                false,
                "%09 %C2%A0%E2%80%A8%E2%80%8D",
            ),
            ("\"", true, "%22"),
            ("\"", false, "\""),
            ("é e\u{301} 😀", true, "é e\u{301} 😀"),
            ("\u{1343f}\u{e0061}", false, "%F0%93%90%BF%F3%A0%81%A1"),
            ("\u{13440}\u{e0080}", false, "\u{13440}\u{e0080}"),
        ] {
            assert_eq!(
                encode(oxc_str::JSStr::from(input).chars(), quoted),
                expected,
                "{input:?}"
            );
        }
    }

    #[test]
    fn lone_surrogates_are_distinct_from_scalar_pairs_and_literal_percent_signs() {
        let arena = Allocator::default();
        let source = r#""\uD800/\uDFFF/\uD83D\uDE00/%uD800""#;
        let expr = Parser::new(&arena, source, SourceType::ts())
            .parse_expression()
            .unwrap();
        let Expression::StringLiteral(lit) = expr else {
            panic!("expected a string")
        };
        assert_eq!(
            encode(lit.value.chars(), true),
            "%uD800%2F%uDFFF%2F😀%2F%25uD800"
        );
    }

    fn unicode_members(pattern: &str) -> Vec<char> {
        use regex_syntax::hir::{Class, HirKind};
        let hir = regex_syntax::Parser::new().parse(pattern).unwrap();
        let HirKind::Class(Class::Unicode(class)) = hir.kind() else {
            panic!("expected Unicode character class for {pattern}");
        };
        class
            .ranges()
            .iter()
            .flat_map(|r| r.start()..=r.end())
            .collect()
    }

    #[test]
    fn recovered_jsx_names_resume_after_an_invalid_escape() {
        for (raw, expected) in [
            (r"a\u{+41}\u0062", "a%5Cu%7B+41%7Db"),
            (r"a\u+041\u0062", "a%5Cu+041b"),
            (r"a\u{\u{\u0062", "a%5Cu%7B%5Cu%7Bb"),
            (r"a\uD800\u0062", "a%5CuD800b"),
            (r"a\u0", "a%5Cu0"),
        ] {
            assert_eq!(jsx_name(raw), expected, "{raw}");
        }
    }

    #[test]
    fn pin_every_unicode_16_format_control_and_its_encoding() {
        let expected = unicode_members(r"\p{Cf}");
        assert_eq!(expected.len(), 170);
        let actual: Vec<_> = (char::MIN..=char::MAX)
            .filter(|&ch| is_format_control(ch))
            .collect();
        assert_eq!(actual, expected);
        for ch in expected {
            let mut bytes = [0; 4];
            let text = ch.encode_utf8(&mut bytes);
            let mut encoded = String::new();
            for b in text.bytes() {
                write!(encoded, "%{b:02X}").unwrap();
            }
            assert_eq!(unquoted(text), encoded, "U+{:04X}", u32::from(ch));
        }
    }

    #[test]
    fn the_reserved_set_is_stable_across_toolchain_unicode_versions() {
        let mut expected = std::collections::BTreeSet::from_iter(unicode_members(
            r"[\p{Cf}\p{Cc}\p{White_Space}]",
        ));
        expected.remove(&' ');
        expected.extend("%:/\\*?[]{}|`".chars());
        for quoted in [false, true] {
            if quoted {
                expected.insert('"');
            }
            let actual: Vec<_> = (char::MIN..=char::MAX)
                .filter(|&ch| reserved(ch, quoted))
                .collect();
            assert_eq!(actual, expected.iter().copied().collect::<Vec<_>>());
        }
    }

    #[test]
    fn transparent_wrappers_end_at_the_direct_value() {
        for (source, direct) in [
            ("((x) as T)! satisfies T", "x"),
            ("<T>(x)", "x"),
            ("x<T>", "x<T>"),
            ("x && y", "x && y"),
        ] {
            let arena = Allocator::default();
            let expr = Parser::new(&arena, source, SourceType::ts())
                .parse_expression()
                .unwrap();
            assert_eq!(direct_value(&expr).span().source_text(source), direct);
        }
    }

    #[test]
    fn named_expressions_keep_roles_and_absorb_bindings() {
        let span = Span::new(10, 20);
        let mut names = Names::default();
        for (kind, expected) in [
            (SiteKind::Binding, "site"),
            (SiteKind::Role, "site::selfName"),
        ] {
            names.sites = vec![Site {
                kind,
                label: "site".into(),
                targets: Targets::One(Target {
                    scope: span,
                    direct: span,
                }),
            }];
            assert_eq!(
                names.resolve(span, Some("selfName"), Unit::FunctionExpression),
                expected
            );
        }
    }

    fn binding_site(
        label: &str,
        scope: Span,
    ) -> Site {
        Site::binding(label.into(), scope, scope)
    }

    #[test]
    fn a_node_outside_its_parent_reclassifies_every_open_site() {
        let mut names = Names::default();
        names.push(binding_site("outer", Span::new(0, 100)));
        names.push(binding_site("later", Span::new(40, 60)));
        names.open(Span::new(0, 30), 0);
        names.open(Span::new(35, 70), 2);
        let compared = site_checks::cross_checked(|| {
            assert_eq!(
                names.resolve(Span::new(45, 55), None, Unit::FunctionExpression),
                "outer::later::<anonymous>"
            );
        });
        assert_eq!(compared, 1);
    }

    #[test]
    fn a_site_that_holds_a_later_node_than_a_newer_site_keeps_its_place() {
        let mut names = Names::default();
        names.push(binding_site("deep", Span::new(20, 30)));
        names.push(binding_site("wide", Span::new(0, 100)));
        names.open(Span::new(0, 100), 0);
        names.open(Span::new(20, 30), 2);
        assert_eq!(
            names.resolve(Span::new(22, 28), None, Unit::FunctionExpression),
            "deep::wide::<anonymous>"
        );
    }

    #[test]
    fn a_target_meets_every_span_that_touches_its_scope() {
        let target = Target {
            scope: Span::new(10, 20),
            direct: Span::new(10, 20),
        };
        for (outer, meets) in [
            ((0, 9), false),
            ((0, 10), true),
            ((12, 18), true),
            ((20, 29), true),
            ((21, 29), false),
        ] {
            assert_eq!(
                target.meets(Span::new(outer.0, outer.1)),
                meets,
                "{outer:?}"
            );
        }
    }

    #[test]
    fn a_span_outside_the_innermost_node_reads_every_open_site() {
        let mut names = Names::default();
        names.push(binding_site("outer", Span::new(0, 100)));
        names.push(binding_site("tail", Span::new(80, 90)));
        names.open(Span::new(0, 100), 0);
        names.open(Span::new(10, 20), 2);
        assert_eq!(
            names.resolve(Span::new(82, 88), None, Unit::FunctionExpression),
            "outer::tail::<anonymous>"
        );
    }

    fn sibling_targets(spans: &[(u32, u32)]) -> Siblings<Target> {
        Siblings::new(
            spans
                .iter()
                .map(|&(start, end)| Target {
                    scope: Span::new(start, end),
                    direct: Span::new(start, end),
                })
                .collect(),
        )
    }

    #[test]
    fn a_sibling_that_starts_inside_a_node_keeps_its_site() {
        let cases = [
            ((0, 9), false),
            ((0, 10), true),
            ((20, 29), true),
            ((21, 29), false),
            ((25, 35), true),
            ((41, 49), false),
            ((61, 70), false),
            ((60, 70), true),
        ];
        let siblings = sibling_targets(&[(10, 20), (30, 40), (50, 60)]);
        for (outer, reached) in cases.iter().chain(cases.iter().rev()) {
            assert_eq!(
                siblings.reaches(Span::new(outer.0, outer.1)),
                *reached,
                "{outer:?}"
            );
        }
    }

    proptest::proptest! {
        #[test]
        fn the_sibling_cursor_finds_what_a_search_finds_in_any_order(
            gaps in proptest::collection::vec(1..4u32, 0..12),
            queries in proptest::collection::vec(0..60u32, 1..24),
        ) {
            let mut start = 0;
            let spans: Vec<_> = gaps
                .iter()
                .map(|gap| {
                    start += gap * 2;
                    (start, start + 1)
                })
                .collect();
            let siblings = sibling_targets(&spans);
            for query in queries {
                let expected = spans.iter().rposition(|&(start, _)| start <= query);
                proptest::prop_assert_eq!(siblings.nearest(query), expected, "{}", query);
            }
        }
    }

    #[test]
    fn leaving_a_call_releases_its_placeholders() {
        let source = "f(() => 1)";
        let arena = Allocator::default();
        let parsed = Parser::new(&arena, source, SourceType::ts())
            .with_config(oxc_parser::config::TokensParserConfig)
            .parse();
        let oxc_ast::ast::Statement::ExpressionStatement(stmt) = &parsed.program.body[0] else {
            panic!("expected expression statement");
        };
        let Expression::CallExpression(call) = &stmt.expression else {
            panic!("expected call")
        };
        let mut names = Names::default();
        let src = Source {
            text: source,
            tokens: &parsed.tokens,
        };
        names.enter(AstKind::CallExpression(call), src);
        assert_eq!(names.placeholders.len(), 1);
        names.leave();
        assert!(names.placeholders.is_empty());
        assert_eq!(names.retained_frames(), (0, 0));
    }

    #[test]
    fn a_wide_call_keeps_one_copy_of_its_callee_label() {
        let callee = "x".repeat(2048);
        let source = format!("{callee}({})", vec!["0"; 512].join(","));
        let arena = Allocator::default();
        let parsed = Parser::new(&arena, &source, SourceType::ts())
            .with_config(oxc_parser::config::TokensParserConfig)
            .parse();
        let oxc_ast::ast::Statement::ExpressionStatement(stmt) = &parsed.program.body[0] else {
            panic!("expected expression statement");
        };
        let Expression::CallExpression(call) = &stmt.expression else {
            panic!("expected call")
        };
        let mut names = Names::default();
        names.enter(
            AstKind::CallExpression(call),
            Source {
                text: &source,
                tokens: &parsed.tokens,
            },
        );
        let label_bytes: usize = names.sites.iter().map(|site| site.label.len()).sum();
        assert!(label_bytes < callee.len() * 2, "{label_bytes} bytes");
    }
}
