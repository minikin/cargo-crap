use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use cargo_crap_core::signals::Measured;
use oxc_allocator::Allocator;
use oxc_ast::AstKind;
use oxc_ast::ast::{
    AccessorProperty, ArrowFunctionExpression, BinaryExpression, Class, ClassBody, ClassElement,
    ClassType, Declaration, Decorator, ExportDeclaration, ExportDefaultDeclaration,
    ExportDefaultDeclarationKind, Expression, Function, FunctionType, LogicalExpression,
    MethodDefinition, MethodDefinitionKind, ObjectProperty, PropertyDefinition, PropertyKey,
    PropertyKind, Statement, StaticBlock, TSClassImplements, TSInterfaceDeclaration, TSType,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{Kind, Parser, Token, config::TokensParserConfig};
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::operator::LogicalOperator;
use oxc_syntax::scope::ScopeFlags;

use crate::fingerprint::{self, Fingerprint, Regions};
use crate::lines::{GitLines, LineIndex, SourceSpan};
use crate::names::{Names, Source, Unit, direct_value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Ordinary,
    Strict(Side),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Base,
    Head,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Clean,
    Recovered,
    SkippedFatal,
}

#[derive(Debug)]
#[non_exhaustive]
pub struct FileAnalysis {
    pub status: FileStatus,
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
    /// Row lines are ECMA-262 lines. This translates them into Git's.
    pub git_lines: GitLines,
}

#[derive(Debug)]
pub struct Row {
    pub file: PathBuf,
    pub name: String,
    pub span: SourceSpan,
    pub body_regions: Vec<SourceSpan>,
    /// Half-open UTF-8 byte ranges of the exact excerpts, in source order, when prints are requested.
    pub excerpt_regions: Vec<std::ops::Range<usize>>,
    pub statement_lines: Vec<u32>,
    pub cyclomatic: u32,
    pub is_arrow: bool,
    pub fingerprint: Fingerprint,
    /// Structural counts and evidence for this row. A written constructor can
    /// own an initializer outside the declaration span used for its line count.
    pub measured: Measured,
}

#[derive(Debug)]
pub struct InputError {
    path: PathBuf,
    side: Option<Side>,
    message: String,
}

impl InputError {
    pub(crate) fn at(
        path: &Path,
        message: impl fmt::Display,
    ) -> Self {
        let message = if path.as_os_str().is_empty() {
            message.to_string()
        } else {
            format!("{}: {message}", path.display())
        };
        Self::reported(path, message)
    }

    pub(crate) fn reported(
        path: &Path,
        message: String,
    ) -> Self {
        Self {
            path: path.to_owned(),
            side: None,
            message,
        }
    }

    pub(crate) fn missing_root(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            side: None,
            message: format!("path does not exist: {}", path.display()),
        }
    }

    pub(crate) fn message(message: impl fmt::Display) -> Self {
        Self {
            path: PathBuf::new(),
            side: None,
            message: message.to_string(),
        }
    }

    /// A failing flag or default glob has an empty path because it has no source file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn side(&self) -> Option<Side> {
        self.side
    }
}

impl fmt::Display for InputError {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        if let Some(side) = self.side {
            let label = match side {
                Side::Base => "base",
                Side::Head => "head",
            };
            write!(f, "{label} ")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for InputError {}

/// # Errors
/// Invalid UTF-8 and unknown extensions fail in either mode. Strict mode also rejects any parse diagnostic.
pub fn analyze(
    path: &Path,
    bytes: &[u8],
    mode: Mode,
) -> Result<FileAnalysis, InputError> {
    analyze_file(path, bytes, mode, false).map(|(file, _)| file)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Capture {
    Scores,
    Prints,
    Excerpts,
}

#[derive(Debug)]
pub(crate) struct HeadAnalysis {
    pub file: FileAnalysis,
    pub prints: Vec<cargo_crap_core::duplicates::model::FunctionPrint>,
    pub source: Option<Vec<u8>>,
}

impl HeadAnalysis {
    pub fn read(
        path: &Path,
        bytes: Vec<u8>,
        mode: Mode,
        capture: Capture,
    ) -> Result<Self, InputError> {
        let (file, prints) = analyze_file(path, &bytes, mode, capture != Capture::Scores)?;
        Ok(Self {
            file,
            prints,
            source: (capture == Capture::Excerpts).then_some(bytes),
        })
    }
}

pub(crate) fn analyze_file(
    path: &Path,
    bytes: &[u8],
    mode: Mode,
    with_prints: bool,
) -> Result<
    (
        FileAnalysis,
        Vec<cargo_crap_core::duplicates::model::FunctionPrint>,
    ),
    InputError,
> {
    let side = match mode {
        Mode::Ordinary => None,
        Mode::Strict(side) => Some(side),
    };
    let error = |message: String| InputError {
        side,
        ..InputError::at(path, message)
    };
    let source = std::str::from_utf8(bytes)
        .map_err(|e| error(format!("invalid UTF-8 at byte {}", e.valid_up_to())))?;
    let grammar = grammar_for(path).map_err(|e| error(e.to_string()))?;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, grammar)
        .with_config(TokensParserConfig)
        .parse();
    // Indexed once, so the recorded translation is the source's on every exit.
    let lines = LineIndex::new(source);
    let mut file = FileAnalysis {
        status: FileStatus::Clean,
        rows: Vec::new(),
        warnings: Vec::new(),
        git_lines: lines.git_lines().clone(),
    };
    if let Some(diagnostic) = parsed.diagnostics.first() {
        // Oxc exposes a fatal flag without tagging the responsible diagnostic.
        // A module error can follow it and a recoverable parser error can precede it.
        let message = if parsed.fatal_error {
            parsed
                .diagnostics
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" | ")
        } else {
            diagnostic.to_string()
        };
        let problem = error(format!("parse error: {message}"));
        if side.is_some() {
            return Err(problem);
        }
        file.warnings.push(problem.to_string());
        if parsed.fatal_error {
            file.status = FileStatus::SkippedFatal;
            return Ok((file, Vec::new()));
        }
        file.status = FileStatus::Recovered;
    }
    let mut collector = Collector::new(path, source, &parsed.tokens, lines);
    collector.visit_program(&parsed.program);
    let prints = fingerprint::compute(source, &parsed.tokens, &parsed.program, &collector.regions);
    for ((row, print), body) in collector.rows.iter_mut().zip(prints).zip(collector.bodies) {
        row.fingerprint = print;
        row.measured = body.finish(row.span, &collector.lines);
    }
    if with_prints {
        for (row, regions) in collector.rows.iter_mut().zip(collector.regions) {
            row.excerpt_regions = regions
                .selected
                .into_iter()
                .map(|span| span.start as usize..span.end as usize)
                .collect();
            row.excerpt_regions.sort_unstable_by_key(|r| r.start);
        }
    }
    collector.rows.sort_by_key(|row| row.span.start);
    crate::names::assign_ordinals(collector.rows.iter_mut().map(|row| &mut row.name));
    for row in &mut collector.rows {
        row.statement_lines.sort_unstable();
        row.statement_lines.dedup();
    }
    file.rows = collector.rows;
    let prints = if with_prints {
        crate::duplicates::normalize::collect(
            &parsed.program,
            &file.rows,
            &collector.lines,
            &allocator,
            &parsed.tokens,
        )
    } else {
        Vec::new()
    };
    Ok((file, prints))
}

pub(crate) fn grammar_for(path: &Path) -> Result<SourceType, oxc_span::UnknownExtension> {
    SourceType::from_path(path)
        .or_else(|error| {
            crate::discover::source_extension(path).map_or(Err(error), SourceType::from_extension)
        })
        .map(|grammar| grammar.with_jsx(grammar.is_javascript()))
}

pub(crate) fn static_block_span(
    block: &StaticBlock<'_>,
    tokens: &[Token],
) -> Span {
    // Oxc includes the modifiers and any recovered decorators in the block span.
    let inside = block
        .body
        .first()
        .map_or_else(|| block.span.end - 1, |s| s.span().start);
    let open = tokens.partition_point(|token| token.start() < inside) - 1;
    Span::new(tokens[open].start(), block.span.end)
}

pub(crate) struct Collector<'s> {
    path: &'s Path,
    source: Source<'s>,
    lines: LineIndex,
    rows: Vec<Row>,
    regions: Vec<Regions>,
    bodies: Vec<crate::signals::Body>,
    predicates: Vec<crate::signals::Predicate>,
    owner: Option<usize>,
    names: Names,
    method: Option<Method>,
    constructor: Option<Constructor>,
    // Parameter decorators run at definition time while their callbacks retain the method's name.
    parameter_decorator_owners: HashMap<u32, Option<usize>>,
}

#[derive(Clone, Copy)]
struct Method {
    function: Span,
    start: u32,
    key: Option<Span>,
}

#[derive(Clone, Copy)]
struct Constructor {
    row: usize,
    written: Option<Span>,
}

impl<'s> Collector<'s> {
    fn include_export_modifiers(
        &mut self,
        first: usize,
        start: u32,
    ) {
        if let Some(row) = self.rows.get_mut(first) {
            row.span.start = self.lines.position(start);
        }
        if let Some(region) = self
            .regions
            .get_mut(first)
            .and_then(|r| r.selected.first_mut())
        {
            region.start = start;
        }
    }

    fn new(
        path: &'s Path,
        source: &'s str,
        tokens: &'s [Token],
        lines: LineIndex,
    ) -> Self {
        Self {
            path,
            source: Source {
                text: source,
                tokens,
            },
            lines,
            rows: Vec::new(),
            regions: Vec::new(),
            bodies: Vec::new(),
            predicates: Vec::new(),
            owner: None,
            names: Names::default(),
            method: None,
            constructor: None,
            parameter_decorator_owners: HashMap::new(),
        }
    }

    fn new_row(
        &mut self,
        name: String,
        span: Span,
        is_arrow: bool,
    ) -> usize {
        let index = self.rows.len();
        self.rows.push(Row {
            file: self.path.to_owned(),
            name,
            span: self.lines.span(span),
            body_regions: Vec::new(),
            excerpt_regions: Vec::new(),
            statement_lines: Vec::new(),
            cyclomatic: 1,
            is_arrow,
            fingerprint: Fingerprint::UNSET,
            measured: Measured::default(),
        });
        self.regions.push(Regions::default());
        self.bodies.push(crate::signals::Body::default());
        index
    }

    fn with_owner(
        &mut self,
        row: usize,
        visit: impl FnOnce(&mut Self),
    ) {
        let previous = self.owner.replace(row);
        visit(self);
        self.owner = previous;
    }

    fn in_callable(
        &mut self,
        name: String,
        span: Span,
        body: Span,
        is_arrow: bool,
        omit: Option<Span>,
        visit: impl FnOnce(&mut Self, usize),
    ) {
        let row = match self.constructor {
            Some(ctor) if ctor.written == Some(span) => ctor.row,
            _ => self.new_row(name.clone(), span, is_arrow),
        };
        self.rows[row].body_regions.push(self.lines.span(body));
        self.regions[row].selected.push(span);
        self.regions[row].omitted.extend(omit);
        self.with_owner(row, |v| v.with_name(name, |v| visit(v, row)));
    }

    fn constructor_for_fields(
        &mut self,
        body: &ClassBody<'_>,
    ) -> Option<Constructor> {
        let mut regions = body.body.iter().filter_map(|element| match element {
            ClassElement::PropertyDefinition(p) if !p.r#static && !p.declare => {
                p.value.as_ref().map(GetSpan::span)
            },
            ClassElement::AccessorProperty(p)
                if !p.r#static && !Self::declared_accessor(self.source.tokens, p) =>
            {
                p.value.as_ref().map(GetSpan::span)
            },
            _ => None,
        });
        let first = regions.next()?;
        let written = body.body.iter().find_map(|element| match element {
            ClassElement::MethodDefinition(m)
                if m.kind == MethodDefinitionKind::Constructor && m.value.body.is_some() =>
            {
                Some(m.span)
            },
            _ => None,
        });
        let span = written.unwrap_or_else(|| first.merge(regions.next_back().unwrap_or(first)));
        let name = self
            .names
            .resolve(span, Some("constructor"), Unit::FunctionDeclaration);
        Some(Constructor {
            row: self.new_row(name, span, false),
            written,
        })
    }

    fn visit_initializer(
        &mut self,
        value: &Expression<'_>,
        is_static: bool,
    ) {
        let inner = direct_value(value);
        let span = value.span();
        let row = if is_static {
            if matches!(
                inner,
                Expression::FunctionExpression(_)
                    | Expression::ArrowFunctionExpression(_)
                    | Expression::ClassExpression(_)
            ) {
                self.visit_expression(value);
                return;
            }
            let name = self
                .names
                .resolve(inner.span(), None, Unit::FunctionExpression);
            self.new_row(name, span, false)
        } else if let Some(ctor) = self.constructor {
            ctor.row
        } else {
            self.visit_expression(value);
            return;
        };
        self.rows[row].body_regions.push(self.lines.span(span));
        self.regions[row].selected.push(span);
        self.bodies[row].add_chunk(span);
        self.with_owner(row, |v| {
            v.record_statement(span);
            v.visit_expression(value);
        });
    }

    pub(crate) fn declared_accessor(
        tokens: &[Token],
        property: &AccessorProperty<'_>,
    ) -> bool {
        // On recovery Oxc retains the initializer but drops the illegal declare modifier.
        let start = property
            .decorators
            .last()
            .map_or(property.span.start, |d| d.span.end);
        let first = tokens.partition_point(|token| token.start() < start);
        let key = property.key.span().start;
        tokens[first..]
            .iter()
            .take_while(|token| token.start() < key)
            .any(|token| token.kind() == Kind::Declare)
    }

    fn visit_field<'a>(
        &mut self,
        node: AstKind<'a>,
        decorators: &oxc_allocator::Vec<'a, Decorator<'a>>,
        key: &PropertyKey<'a>,
        value: Option<&Expression<'a>>,
        is_static: bool,
    ) {
        self.enter_node(node);
        self.visit_decorators(decorators);
        self.visit_property_key(key);
        if let Some(value) = value {
            self.visit_initializer(value, is_static);
        }
        self.leave_node(node);
    }

    fn visit_declared_field<'a>(
        &mut self,
        decorators: &oxc_allocator::Vec<'a, Decorator<'a>>,
        key: &PropertyKey<'a>,
    ) {
        if !decorators.is_empty() {
            self.visit_decorators(decorators);
            self.visit_property_key(key);
        }
    }

    fn remember_parameter_decorators(
        &mut self,
        params: &oxc_ast::ast::FormalParameters<'_>,
    ) {
        let decorators = params
            .items
            .iter()
            .map(|p| &p.decorators)
            .chain(params.rest.iter().map(|p| &p.decorators));
        self.parameter_decorator_owners
            .extend(decorators.flatten().map(|d| (d.span.start, self.owner)));
    }

    fn record_statement(
        &mut self,
        span: Span,
    ) {
        if let Some(owner) = self.owner {
            self.rows[owner]
                .statement_lines
                .push(self.lines.position(span.start).line);
        }
    }

    fn with_name(
        &mut self,
        name: String,
        visit: impl FnOnce(&mut Self),
    ) {
        let enclosing = std::mem::replace(&mut self.names, Names::enclosing(name));
        visit(self);
        self.names = enclosing;
    }

    fn with_method(
        &mut self,
        method: Method,
        visit: impl FnOnce(&mut Self),
    ) {
        let enclosing = self.method.replace(method);
        visit(self);
        self.method = enclosing;
    }

    /// A computed key's extent includes its brackets, which lie between the
    /// member's start and its function's.
    fn key_extent(
        &self,
        key: &PropertyKey<'_>,
        computed: bool,
        member: Span,
    ) -> Span {
        let span = key.span();
        if !computed {
            return span;
        }
        let tokens = self.source.tokens;
        let at = |offset: u32| tokens.partition_point(|t| t.start() < offset);
        let open = tokens[at(member.start)..at(span.start)]
            .iter()
            .rfind(|t| t.kind() == Kind::LBrack)
            .map_or(span.start, Token::start);
        let close = tokens[at(span.end)..at(member.end)]
            .iter()
            .find(|t| t.kind() == Kind::RBrack)
            .map_or(span.end, Token::end);
        Span::new(open, close)
    }
}

fn is_decision(kind: AstKind<'_>) -> bool {
    match kind {
        AstKind::IfStatement(_)
        | AstKind::ConditionalExpression(_)
        | AstKind::ForStatement(_)
        | AstKind::ForInStatement(_)
        | AstKind::ForOfStatement(_)
        | AstKind::WhileStatement(_)
        | AstKind::DoWhileStatement(_)
        | AstKind::CatchClause(_) => true,
        AstKind::SwitchCase(case) => case.test.is_some(),
        AstKind::AssignmentExpression(expr) => expr.operator.is_logical(),
        _ => false,
    }
}

fn executable_declaration(decl: &Declaration<'_>) -> bool {
    if decl.declare() {
        return false;
    }
    match decl {
        Declaration::FunctionDeclaration(f) => f.body.is_some(),
        Declaration::TSImportEqualsDeclaration(import) => import.import_kind.is_value(),
        _ => !decl.is_type(),
    }
}

fn executable_statement(statement: &Statement<'_>) -> bool {
    match statement {
        Statement::BlockStatement(_) | Statement::EmptyStatement(_) => false,
        Statement::ExportDeclaration(export) => executable_declaration(&export.declaration),
        Statement::ImportDeclaration(import) => import.import_kind.is_value(),
        Statement::ExportNamedDeclaration(export) => export.export_kind.is_value(),
        Statement::ExportFromDeclaration(export) => export.export_kind.is_value(),
        Statement::ExportAllDeclaration(export) => export.export_kind.is_value(),
        Statement::ExportDefaultDeclaration(export) => match &export.declaration {
            ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => false,
            ExportDefaultDeclarationKind::FunctionDeclaration(f) => f.body.is_some(),
            _ => true,
        },
        _ => statement
            .as_declaration()
            .is_none_or(executable_declaration),
    }
}

pub(crate) struct Spine {
    decisions: u32,
    bool_ops: u32,
}

/// Kept in step with `visit_binary_chain`, which documents why only this one
/// reports a `Spine` and only that one unwraps expression wrappers.
pub(crate) fn visit_logical_operands<'a>(
    root: &LogicalExpression<'a>,
    mut visit: impl FnMut(&Expression<'a>),
) -> Spine {
    let mut pending = vec![&root.right, &root.left];
    let mut decisions = 1;
    let mut bool_ops = u32::from(root.operator != LogicalOperator::Coalesce);
    while let Some(expr) = pending.pop() {
        if let Expression::LogicalExpression(child) = expr {
            decisions += 1;
            bool_ops += u32::from(child.operator != LogicalOperator::Coalesce);
            pending.push(&child.right);
            pending.push(&child.left);
        } else {
            visit(expr);
        }
    }
    Spine {
        decisions,
        bool_ops,
    }
}

/// One expression wrapper, split so that its inner expression can be walked
/// from a work stack instead of a recursive call.
struct Wrapper<'a, 'b> {
    kind: AstKind<'a>,
    inner: &'b Expression<'a>,
    /// A `<T>expr` assertion visits its type before the inner expression.
    lead: Option<&'b TSType<'a>>,
    /// An `as` or `satisfies` cast visits its type after it.
    tail: Option<&'b TSType<'a>>,
}

/// The wrappers that can carry a chain: the ones
/// `Expression::get_inner_expression` unwraps, less
/// `TSInstantiationExpression`. An instantiation applies to a reference, so
/// no binary node can sit inside one (`(a + b)<T>` parses as comparisons),
/// which leaves it an ordinary leaf operand for the recursive walk.
fn chain_wrapper<'a, 'b, V: Visit<'a>>(
    visitor: &V,
    expr: &'b Expression<'a>,
) -> Option<Wrapper<'a, 'b>> {
    let (kind, inner, lead, tail) = match expr {
        Expression::ParenthesizedExpression(n) => (
            AstKind::ParenthesizedExpression(visitor.alloc(n)),
            &n.expression,
            None,
            None,
        ),
        Expression::TSNonNullExpression(n) => (
            AstKind::TSNonNullExpression(visitor.alloc(n)),
            &n.expression,
            None,
            None,
        ),
        Expression::TSAsExpression(n) => (
            AstKind::TSAsExpression(visitor.alloc(n)),
            &n.expression,
            None,
            Some(&n.type_annotation),
        ),
        Expression::TSSatisfiesExpression(n) => (
            AstKind::TSSatisfiesExpression(visitor.alloc(n)),
            &n.expression,
            None,
            Some(&n.type_annotation),
        ),
        Expression::TSTypeAssertion(n) => (
            AstKind::TSTypeAssertion(visitor.alloc(n)),
            &n.expression,
            Some(&n.type_annotation),
            None,
        ),
        _ => return None,
    };
    Some(Wrapper {
        kind,
        inner,
        lead,
        tail,
    })
}

/// Oxc nests one node per operator, so a recursive walk of a generated
/// `a + b + c + ...` chain can exhaust the stack on valid input. A wrapper
/// would hand the chain back to the recursive walk, both between two binary
/// nodes, as in `x as number + x as number + x`, and nested on one operand,
/// as in `a + x!!!`, so wrappers ride the same stack and are walked here
/// exactly as their `walk_*` would.
///
/// The chain nodes themselves bypass `enter_node`, which no complexity,
/// signal or naming rule keys on. Keep this in step with
/// `visit_logical_operands`: that one reports a `Spine` and does not unwrap
/// wrappers, because only parentheses can sit between two logical nodes and
/// the parser bounds their depth first. The duplicate normalizer tags each
/// chain node, so it walks chains itself.
pub(crate) fn visit_binary_chain<'a, V: Visit<'a>>(
    visitor: &mut V,
    root: &BinaryExpression<'a>,
) {
    enum Step<'a, 'b> {
        Operand(&'b Expression<'a>),
        Leave(Wrapper<'a, 'b>),
    }
    // A stack pops in reverse, so the left operand is pushed last.
    let mut work = vec![Step::Operand(&root.right), Step::Operand(&root.left)];
    while let Some(step) = work.pop() {
        match step {
            Step::Operand(expr) => {
                if let Expression::BinaryExpression(child) = expr {
                    work.push(Step::Operand(&child.right));
                    work.push(Step::Operand(&child.left));
                } else if let Some(wrapper) = chain_wrapper(visitor, expr) {
                    visitor.enter_node(wrapper.kind);
                    visitor.visit_span(&wrapper.kind.span());
                    if let Some(annotation) = wrapper.lead {
                        visitor.visit_ts_type(annotation);
                    }
                    let inner = wrapper.inner;
                    work.push(Step::Leave(wrapper));
                    work.push(Step::Operand(inner));
                } else {
                    visitor.visit_expression(expr);
                }
            },
            Step::Leave(wrapper) => {
                if let Some(annotation) = wrapper.tail {
                    visitor.visit_ts_type(annotation);
                }
                visitor.leave_node(wrapper.kind);
            },
        }
    }
}

impl<'a> Visit<'a> for Collector<'_> {
    fn visit_decorator(
        &mut self,
        decorator: &Decorator<'a>,
    ) {
        let owner = self
            .parameter_decorator_owners
            .remove(&decorator.span.start)
            .unwrap_or(self.owner);
        let previous = std::mem::replace(&mut self.owner, owner);
        walk::walk_decorator(self, decorator);
        self.owner = previous;
    }

    fn visit_class_body(
        &mut self,
        body: &ClassBody<'a>,
    ) {
        let previous = self.constructor;
        self.constructor = self.constructor_for_fields(body);
        walk::walk_class_body(self, body);
        self.constructor = previous;
    }

    fn visit_static_block(
        &mut self,
        block: &StaticBlock<'a>,
    ) {
        let span = static_block_span(block, self.source.tokens);
        let name = self
            .names
            .resolve(span, Some("<static-block>"), Unit::FunctionDeclaration);
        self.in_callable(name, span, span, false, None, |v, _| {
            walk::walk_static_block(v, block);
        });
    }

    fn visit_method_definition(
        &mut self,
        method: &MethodDefinition<'a>,
    ) {
        if method.value.body.is_none() {
            return;
        }
        let member = Span::new(method.span.start, method.value.span.start);
        let key = (method.kind != MethodDefinitionKind::Constructor)
            .then(|| self.key_extent(&method.key, method.computed, member));
        let method_site = Method {
            function: method.value.span,
            start: method.span.start,
            key,
        };
        self.with_method(method_site, |v| {
            walk::walk_method_definition(v, method);
        });
    }

    fn visit_object_property(
        &mut self,
        property: &ObjectProperty<'a>,
    ) {
        if property.method || property.kind != PropertyKind::Init {
            let function = property.value.span();
            let member = Span::new(property.span.start, function.start);
            let method = Method {
                function,
                start: property.span.start,
                key: Some(self.key_extent(&property.key, property.computed, member)),
            };
            self.with_method(method, |v| {
                walk::walk_object_property(v, property);
            });
        } else {
            walk::walk_object_property(self, property);
        }
    }

    fn visit_statement(
        &mut self,
        statement: &Statement<'a>,
    ) {
        if executable_statement(statement) {
            self.record_statement(statement.span());
        }
        walk::walk_statement(self, statement);
    }

    fn visit_export_declaration(
        &mut self,
        export: &ExportDeclaration<'a>,
    ) {
        let first = self.rows.len();
        walk::walk_export_declaration(self, export);
        if matches!(export.declaration, Declaration::FunctionDeclaration(_)) {
            self.include_export_modifiers(first, export.span.start);
        }
    }

    fn visit_export_default_declaration(
        &mut self,
        export: &ExportDefaultDeclaration<'a>,
    ) {
        let first = self.rows.len();
        walk::walk_export_default_declaration(self, export);
        if matches!(
            export.declaration,
            ExportDefaultDeclarationKind::FunctionDeclaration(_)
        ) {
            self.include_export_modifiers(first, export.span.start);
        }
    }

    fn visit_declaration(
        &mut self,
        decl: &Declaration<'a>,
    ) {
        if !decl.declare() {
            walk::walk_declaration(self, decl);
        }
    }

    fn visit_ts_type(
        &mut self,
        _: &TSType<'a>,
    ) {
    }

    fn visit_ts_interface_declaration(
        &mut self,
        _: &TSInterfaceDeclaration<'a>,
    ) {
    }

    fn visit_ts_type_alias_declaration(
        &mut self,
        _: &oxc_ast::ast::TSTypeAliasDeclaration<'a>,
    ) {
    }

    fn visit_ts_class_implements(
        &mut self,
        _: &TSClassImplements<'a>,
    ) {
    }

    fn visit_property_definition(
        &mut self,
        property: &PropertyDefinition<'a>,
    ) {
        if property.declare {
            self.visit_declared_field(&property.decorators, &property.key);
            return;
        }
        self.visit_field(
            AstKind::PropertyDefinition(self.alloc(property)),
            &property.decorators,
            &property.key,
            property.value.as_ref(),
            property.r#static,
        );
    }

    fn visit_accessor_property(
        &mut self,
        property: &AccessorProperty<'a>,
    ) {
        if Self::declared_accessor(self.source.tokens, property) {
            self.visit_declared_field(&property.decorators, &property.key);
            return;
        }
        self.visit_field(
            AstKind::AccessorProperty(self.alloc(property)),
            &property.decorators,
            &property.key,
            property.value.as_ref(),
            property.r#static,
        );
    }

    fn visit_binary_expression(
        &mut self,
        root: &BinaryExpression<'a>,
    ) {
        visit_binary_chain(self, root);
    }

    fn visit_logical_expression(
        &mut self,
        root: &LogicalExpression<'a>,
    ) {
        let Spine {
            decisions,
            bool_ops,
        } = visit_logical_operands(root, |expr| self.visit_expression(expr));
        if let Some(owner) = self.owner {
            self.rows[owner].cyclomatic += decisions;
            if let Some(predicate) = self.predicates.last_mut() {
                predicate.add(owner, root.span, bool_ops);
            }
        }
    }

    fn enter_node(
        &mut self,
        kind: AstKind<'a>,
    ) {
        self.names.enter(kind, self.source);
        if let AstKind::Directive(directive) = kind {
            self.record_statement(directive.span);
        }
        if let Some(owner) = self.owner {
            if let Some(test) = crate::signals::test_span(kind) {
                self.predicates
                    .push(crate::signals::Predicate::new(owner, test));
            }
            self.bodies[owner].observe(kind);
            self.rows[owner].cyclomatic += u32::from(is_decision(kind));
        }
    }

    fn leave_node(
        &mut self,
        kind: AstKind<'a>,
    ) {
        // Owner changes are scoped, so enter_node and leave_node see the same owner.
        if self.owner.is_some() && crate::signals::test_span(kind).is_some() {
            let test = self
                .predicates
                .pop()
                .expect("each control test enters before it leaves");
            self.bodies[test.owner].record_test(&test);
        }
        self.names.leave();
    }

    fn visit_function(
        &mut self,
        function: &Function<'a>,
        flags: ScopeFlags,
    ) {
        if let Some(body) = &function.body {
            self.remember_parameter_decorators(&function.params);
            let unit = if function.r#type == FunctionType::FunctionDeclaration {
                Unit::FunctionDeclaration
            } else {
                Unit::FunctionExpression
            };
            let name = self.names.resolve(
                function.span,
                function.id.as_ref().map(|id| id.name.as_str()),
                unit,
            );
            let mut span = function.span;
            let mut omit = function.id.as_ref().map(|id| id.span);
            if let Some(method) = self.method
                && method.function == span
            {
                span.start = method.start;
                omit = method.key;
            }
            self.in_callable(name, span, body.span, false, omit, |visitor, _| {
                walk::walk_function(visitor, function, flags);
            });
        }
    }

    fn visit_arrow_function_expression(
        &mut self,
        arrow: &ArrowFunctionExpression<'a>,
    ) {
        self.remember_parameter_decorators(&arrow.params);
        let name = self
            .names
            .resolve(arrow.span, None, Unit::FunctionExpression);
        self.in_callable(
            name,
            arrow.span,
            arrow.body.span(),
            true,
            None,
            |visitor, row| {
                if let Some(expr) = arrow.body.as_expression() {
                    visitor.record_statement(expr.span());
                    visitor.bodies[row].add_chunk(expr.span());
                }
                walk::walk_arrow_function_expression(visitor, arrow);
            },
        );
    }

    fn visit_class(
        &mut self,
        class: &Class<'a>,
    ) {
        let unit = if class.r#type == ClassType::ClassDeclaration {
            Unit::ClassDeclaration
        } else {
            Unit::ClassExpression
        };
        let name = self.names.resolve(
            class.span,
            class.id.as_ref().map(|id| id.name.as_str()),
            unit,
        );
        self.with_name(name, |v| walk::walk_class(v, class));
    }
}

#[cfg(test)]
mod tests {
    use oxc_ast::ast::TSTypeParameterInstantiation;

    use super::*;

    #[test]
    fn the_binding_name_does_not_determine_the_arrow_flag() {
        for (source, is_arrow) in [
            ("const f = () => 1", true),
            ("const f = () => { return 1 }", true),
            ("const f = function () { return 1 }", false),
        ] {
            let file = analyze(Path::new("a.ts"), source.as_bytes(), Mode::Ordinary).unwrap();
            let [row] = &file.rows[..] else {
                panic!("{source} produced {:?}", file.rows)
            };
            assert_eq!((row.name.as_str(), row.is_arrow), ("f", is_arrow));
        }
        let source = b"class C { a = 1; constructor() {} method() {} static s = build(() => 1) }";
        let file = analyze(Path::new("a.ts"), source, Mode::Ordinary).unwrap();
        let rows: Vec<_> = file
            .rows
            .iter()
            .map(|row| (row.name.as_str(), row.is_arrow))
            .collect();
        assert_eq!(
            rows,
            [
                ("C::constructor", false),
                ("C::method", false),
                ("C::static s", false),
                ("C::static s::build()", true)
            ]
        );
    }

    #[test]
    fn completed_statements_release_their_naming_sites() {
        // Disjoint spans mask stale frames in the output, but retaining each
        // completed sibling would make the next lookup scan the entire file.
        let source = "const a = factory(() => 1); const b = factory(() => 2);";
        let arena = Allocator::default();
        let parsed = Parser::new(&arena, source, SourceType::ts())
            .with_config(TokensParserConfig)
            .parse();
        let mut collector = Collector::new(
            Path::new("scopes.ts"),
            source,
            &parsed.tokens,
            LineIndex::new(source),
        );
        for statement in &parsed.program.body {
            collector.visit_statement(statement);
            assert_eq!(collector.names.retained_frames(), (0, 0));
        }
    }

    #[test]
    fn explicit_module_extensions_keep_their_module_kind() {
        for (path, kind) in [
            ("a.mjs", oxc_span::ModuleKind::Module),
            ("a.mts", oxc_span::ModuleKind::Module),
            ("a.cjs", oxc_span::ModuleKind::CommonJS),
            ("a.cts", oxc_span::ModuleKind::CommonJS),
        ] {
            assert_eq!(
                grammar_for(Path::new(path)).unwrap().module_kind(),
                kind,
                "{path}"
            );
        }
    }

    #[test]
    fn decision_table() {
        for (body, expected) in [
            ("return x", 1),
            ("if (x) {} else if (y) {} else {}", 3),
            ("return x ? y : 0", 2),
            ("for (;;) { break }", 2),
            ("for (const k in xs) {}", 2),
            ("for (const v of xs) {}", 2),
            ("while (x) { break }", 2),
            ("do {} while (x)", 2),
            ("switch (x) { case 1: case 2: break; default: }", 3),
            ("try {} catch {} finally {}", 2),
            ("return x && y", 2),
            ("return x || y", 2),
            ("return x ?? y", 2),
            ("x &&= y", 2),
            ("x ||= y", 2),
            ("x ??= y", 2),
            ("x = y; return x?.a?.b", 1),
            ("type R<T> = T extends string ? 0 : 1; return x", 1),
            ("type T = { [x && 'a']: number }; return x", 1),
        ] {
            let source = format!("function f(x, y, xs) {{ {body} }}");
            let allocator = Allocator::default();
            let parsed = Parser::new(&allocator, &source, SourceType::ts())
                .with_config(TokensParserConfig)
                .parse();
            assert!(
                parsed.diagnostics.is_empty(),
                "{body}: {:?}",
                parsed.diagnostics
            );
            let mut collector = Collector::new(
                Path::new("table.ts"),
                &source,
                &parsed.tokens,
                LineIndex::new(&source),
            );
            collector.visit_program(&parsed.program);
            assert_eq!(collector.rows[0].cyclomatic, expected, "{body}");
            let file = analyze(
                Path::new("table.ts"),
                source.as_bytes(),
                Mode::Strict(Side::Base),
            )
            .unwrap();
            assert_eq!(file.rows[0].cyclomatic, expected, "{body}");
        }
    }

    /// Records the walk so the iterative chain traversal can be compared with
    /// oxc's recursive one. Chain nodes are left out because bypassing their
    /// `enter_node` is the one intended difference.
    #[derive(Default)]
    struct Trace {
        events: Vec<(&'static str, u32, u32)>,
        iterative: bool,
        chains: usize,
        depth: usize,
        /// Deepest nesting of the chain walk. Wrappers that ride the stack
        /// keep it at 1; one handed back to the recursive walk raises it.
        deepest: usize,
    }

    impl Trace {
        fn record(
            &mut self,
            label: &'static str,
            span: Span,
        ) {
            self.events.push((label, span.start, span.end));
        }
    }

    impl<'a> Visit<'a> for Trace {
        fn enter_node(
            &mut self,
            kind: AstKind<'a>,
        ) {
            if !matches!(kind, AstKind::BinaryExpression(_)) {
                self.record("enter", kind.span());
            }
        }

        fn leave_node(
            &mut self,
            kind: AstKind<'a>,
        ) {
            if !matches!(kind, AstKind::BinaryExpression(_)) {
                self.record("leave", kind.span());
            }
        }

        fn visit_ts_type(
            &mut self,
            ty: &TSType<'a>,
        ) {
            self.record("type", ty.span());
            walk::walk_ts_type(self, ty);
        }

        fn visit_ts_type_parameter_instantiation(
            &mut self,
            arguments: &TSTypeParameterInstantiation<'a>,
        ) {
            self.record("arguments", arguments.span);
            walk::walk_ts_type_parameter_instantiation(self, arguments);
        }

        fn visit_binary_expression(
            &mut self,
            root: &BinaryExpression<'a>,
        ) {
            self.chains += 1;
            self.depth += 1;
            self.deepest = self.deepest.max(self.depth);
            if self.iterative {
                visit_binary_chain(self, root);
            } else {
                walk::walk_binary_expression(self, root);
            }
            self.depth -= 1;
        }
    }

    fn traced(
        source: &str,
        iterative: bool,
    ) -> Trace {
        let arena = Allocator::default();
        let parsed = Parser::new(&arena, source, SourceType::ts())
            .with_config(TokensParserConfig)
            .parse();
        assert!(
            parsed.diagnostics.is_empty(),
            "{source}: {:?}",
            parsed.diagnostics
        );
        let mut trace = Trace {
            iterative,
            ..Trace::default()
        };
        trace.visit_program(&parsed.program);
        trace
    }

    fn operators() -> impl proptest::strategy::Strategy<Value = &'static str> {
        proptest::sample::select(vec![
            "+", "-", "*", "/", "%", "**", "===", "!=", "&", "|", "^", ">>",
        ])
    }

    /// Always joins two subtrees, so every generated source holds a chain.
    /// The wrappers are the ones that can sit between two binary nodes.
    fn binary_sources() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::strategy::Strategy as _;
        let leaf = proptest::sample::select(vec![
            "a",
            "f()",
            "1",
            "d.e",
            "g(() => 1)",
            "j!",
            "(f<number>)",
            "(m)",
            // A bare cast cannot carry a tighter operator, so these stay
            // parenthesized; the unparenthesized form has its own test.
            "(h as number)",
            "(i satisfies number)",
            "(<number>k)",
        ])
        .prop_map(String::from);
        let tree = leaf.prop_recursive(5, 48, 2, |inner| {
            (inner.clone(), operators(), inner)
                .prop_map(|(left, op, right)| format!("{left} {op} {right}"))
        });
        (tree.clone(), operators(), tree)
            .prop_map(|(left, op, right)| format!("{left} {op} {right}"))
    }

    proptest::proptest! {
        #[test]
        fn the_iterative_binary_walk_matches_the_recursive_one(
            expression in binary_sources()
        ) {
            let source = format!("function f(x) {{ return {expression} }}");
            let recursive = traced(&source, false);
            let iterative = traced(&source, true);
            proptest::prop_assert!(recursive.chains > 0, "{source}");
            proptest::prop_assert_eq!(&recursive.events, &iterative.events, "{}", source);
        }
    }

    #[derive(Default)]
    struct BinaryKinds<'a> {
        kinds: Vec<AstKind<'a>>,
    }

    impl<'a> Visit<'a> for BinaryKinds<'a> {
        fn enter_node(
            &mut self,
            kind: AstKind<'a>,
        ) {
            if matches!(kind, AstKind::BinaryExpression(_)) {
                self.kinds.push(kind);
            }
        }
    }

    #[test]
    fn no_scoring_rule_keys_on_a_binary_expression() {
        // The chain walk bypasses enter_node and leave_node for its own
        // nodes, so a rule that began keying on a BinaryExpression would
        // never fire and no end-to-end score could show it. Pin the rules.
        let source = "function f(x, y) { return x + y * y }";
        let arena = Allocator::default();
        let parsed = Parser::new(&arena, source, SourceType::ts())
            .with_config(TokensParserConfig)
            .parse();
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let mut found = BinaryKinds::default();
        found.visit_program(&parsed.program);
        assert_eq!(found.kinds.len(), 2);
        for &kind in &found.kinds {
            assert!(!is_decision(kind), "{:?}", kind.span());
            assert!(
                crate::signals::test_span(kind).is_none(),
                "{:?}",
                kind.span()
            );
        }
        let lines = LineIndex::new(source);
        let whole = Span::new(0, u32::try_from(source.len()).unwrap());
        let measure = |observed: &[AstKind<'_>]| {
            let mut body = crate::signals::Body::default();
            body.add_chunk(whole);
            for &kind in observed {
                body.observe(kind);
            }
            body.finish(lines.span(whole), &lines)
        };
        assert_eq!(measure(&found.kinds), measure(&[]));
    }

    /// Dropping any wrapper arm hands the rest of the chain back to the
    /// recursive walk, which shows up here as a second entry into the chain
    /// walk. Parentheses and a `<T>` assertion nest no deeper than the
    /// parser allows, so this is the only test that can require their arm.
    #[test]
    fn a_wrapper_between_two_binary_nodes_rides_the_chain_stack() {
        for wrapper in [
            "(a + b) as number",
            "(a + b) satisfies number",
            "(a + b)!",
            "<number>(a + b)",
            "(a + b)",
        ] {
            let source = format!("function f(x) {{ return x + {wrapper} + x }}");
            assert_eq!(traced(&source, true).deepest, 1, "{source}");
            assert!(traced(&source, false).deepest > 1, "{source}");
        }
    }

    /// Every wrapper kind a chain can carry, plus an instantiation operand,
    /// which is a leaf whose visit order must still match.
    #[test]
    fn the_iterative_binary_walk_matches_the_recursive_one_through_every_wrapper() {
        for wrapper in [
            "(a + b) as number",
            "(a + b) satisfies number",
            "(a + b)!",
            "<number>(a + b)",
            "(a + b)",
            "(f<number>)",
            "((a + b) as number)! satisfies number",
        ] {
            let source = format!("function f(x) {{ return x + {wrapper} + x }}");
            let recursive = traced(&source, false);
            assert!(recursive.chains > 0, "{source}");
            assert_eq!(recursive.events, traced(&source, true).events, "{source}");
        }
    }
}
