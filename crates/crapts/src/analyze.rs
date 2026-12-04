use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use cargo_crap_core::signals::Measured;
use oxc_allocator::Allocator;
use oxc_ast::AstKind;
use oxc_ast::ast::{
    AccessorProperty, Argument, ArrowFunctionExpression, BinaryExpression, CallExpression, Class,
    ClassBody, ClassElement, ClassType, ComputedMemberExpression, Declaration, Decorator,
    ExportDeclaration, ExportDefaultDeclaration, ExportDefaultDeclarationKind, Expression,
    Function, FunctionType, IdentifierName, LogicalExpression, MethodDefinition,
    MethodDefinitionKind, ObjectProperty, ParenthesizedExpression, PrivateFieldExpression,
    PrivateIdentifier, PropertyDefinition, PropertyKey, PropertyKind, Statement, StaticBlock,
    StaticMemberExpression, TSAsExpression, TSClassImplements, TSInstantiationExpression,
    TSInterfaceDeclaration, TSNonNullExpression, TSSatisfiesExpression, TSType, TSTypeAssertion,
    TSTypeParameterInstantiation, TaggedTemplateExpression, TemplateLiteral,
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
/// Invalid UTF-8 and unknown extensions fail in either mode. Strict mode also
/// rejects any parse diagnostic, nesting deeper than 1,000 levels and an
/// analysis thread that cannot start. Ordinary mode reports each of these as
/// a warning on the file instead.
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

type Analysis = (
    FileAnalysis,
    Vec<cargo_crap_core::duplicates::model::FunctionPrint>,
);

/// Parses and walks on a stack sized for `bytes`, since both recurse once
/// per nesting level.
pub(crate) fn analyze_file(
    path: &Path,
    bytes: &[u8],
    mode: Mode,
    with_prints: bool,
) -> Result<Analysis, InputError> {
    analyze_on(
        crate::nesting::stacks(bytes.len()),
        path,
        bytes,
        mode,
        with_prints,
    )
}

/// Runs the analysis on the first of `stacks` that a thread can start with.
fn analyze_on(
    stacks: [usize; 2],
    path: &Path,
    bytes: &[u8],
    mode: Mode,
    with_prints: bool,
) -> Result<Analysis, InputError> {
    let work = || analyze_here(path, bytes, mode, with_prints);
    let [first, retry] = stacks;
    match crate::nesting::on_stack(first, work).or_else(|_| crate::nesting::on_stack(retry, work)) {
        Ok(analysis) => analysis,
        Err(e) => unstarted(path, mode, &e),
    }
}

/// One file whose thread cannot start ends only that file's analysis, unless
/// a comparison needs it.
fn unstarted(
    path: &Path,
    mode: Mode,
    error: &std::io::Error,
) -> Result<Analysis, InputError> {
    let problem = located(
        path,
        mode,
        format!("cannot start the analysis thread: {error}"),
    );
    if mode != Mode::Ordinary {
        return Err(problem);
    }
    let file = FileAnalysis {
        status: FileStatus::SkippedFatal,
        rows: Vec::new(),
        warnings: vec![problem.to_string()],
        git_lines: GitLines::LF_ONLY,
    };
    Ok((file, Vec::new()))
}

fn located(
    path: &Path,
    mode: Mode,
    message: String,
) -> InputError {
    InputError {
        side: match mode {
            Mode::Ordinary => None,
            Mode::Strict(side) => Some(side),
        },
        ..InputError::at(path, message)
    }
}

fn analyze_here(
    path: &Path,
    bytes: &[u8],
    mode: Mode,
    with_prints: bool,
) -> Result<Analysis, InputError> {
    let strict = mode != Mode::Ordinary;
    let error = |message: String| located(path, mode, message);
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
    if let Some(problem) = problem(&parsed)
        && problem.record(&mut file, strict, error)?
    {
        return Ok((file, Vec::new()));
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

/// What keeps a parse from a clean analysis.
enum Problem {
    /// The parse recovered, so the analysis goes on.
    Recovered(String),
    /// The analysis of the file ends here.
    Fatal(String),
}

impl Problem {
    /// Records the problem on `file`, or fails a strict analysis with it, and
    /// says whether the analysis of the file ends here.
    fn record(
        self,
        file: &mut FileAnalysis,
        strict: bool,
        error: impl Fn(String) -> InputError,
    ) -> Result<bool, InputError> {
        let (message, fatal) = match self {
            Self::Recovered(message) => (message, false),
            Self::Fatal(message) => (message, true),
        };
        let problem = error(message);
        if strict {
            return Err(problem);
        }
        file.warnings.push(problem.to_string());
        file.status = if fatal {
            FileStatus::SkippedFatal
        } else {
            FileStatus::Recovered
        };
        Ok(fatal)
    }
}

/// A parse diagnostic, nesting past the limit, or both in one message with
/// the diagnostic first.
fn problem(parsed: &oxc_parser::ParserReturn<'_>) -> Option<Problem> {
    let parse = parse_error(parsed);
    if parsed.fatal_error {
        return parse.map(Problem::Fatal);
    }
    if !crate::nesting::too_deep(&parsed.program) {
        return parse.map(Problem::Recovered);
    }
    let too_deep = crate::nesting::TOO_DEEP;
    Some(Problem::Fatal(parse.map_or_else(
        || too_deep.to_owned(),
        |parse| format!("{parse}, and {too_deep}"),
    )))
}

fn parse_error(parsed: &oxc_parser::ParserReturn<'_>) -> Option<String> {
    let diagnostic = parsed.diagnostics.first()?;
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
    Some(format!("parse error: {message}"))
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

/// What a split wrapper's or link's `walk_*` visits beside its inner
/// expression. Every part but a `Lead` is visited after it.
#[derive(Clone, Copy)]
pub(crate) enum Slot<'a, 'b> {
    None,
    /// The type of a `<T>expr` assertion, visited before the inner
    /// expression.
    Lead(&'b TSType<'a>),
    /// The type of an `as` or `satisfies` cast.
    Tail(&'b TSType<'a>),
    /// The type arguments of an instantiation.
    TypeArguments(&'b TSTypeParameterInstantiation<'a>),
    Property(&'b IdentifierName<'a>),
    Field(&'b PrivateIdentifier<'a>),
    Subscript(&'b Expression<'a>),
    Arguments(
        Option<&'b TSTypeParameterInstantiation<'a>>,
        &'b oxc_allocator::Vec<'a, Argument<'a>>,
    ),
    Quasi(
        Option<&'b TSTypeParameterInstantiation<'a>>,
        &'b TemplateLiteral<'a>,
    ),
}

impl<'a> Slot<'a, '_> {
    /// Visits the parts a `walk_*` visits after the inner expression.
    pub(crate) fn visit_after<V: Visit<'a>>(
        self,
        visitor: &mut V,
    ) {
        match self {
            Self::None | Self::Lead(_) => {},
            Self::Tail(annotation) => visitor.visit_ts_type(annotation),
            Self::TypeArguments(arguments) => {
                visitor.visit_ts_type_parameter_instantiation(arguments);
            },
            Self::Property(property) => visitor.visit_identifier_name(property),
            Self::Field(field) => visitor.visit_private_identifier(field),
            Self::Subscript(subscript) => visitor.visit_expression(subscript),
            Self::Arguments(types, arguments) => {
                visit_type_arguments(visitor, types);
                visitor.visit_arguments(arguments);
            },
            Self::Quasi(types, quasi) => {
                visit_type_arguments(visitor, types);
                visitor.visit_template_literal(quasi);
            },
        }
    }
}

fn visit_type_arguments<'a, V: Visit<'a>>(
    visitor: &mut V,
    types: Option<&TSTypeParameterInstantiation<'a>>,
) {
    if let Some(types) = types {
        visitor.visit_ts_type_parameter_instantiation(types);
    }
}

/// One expression wrapper or chain link, split so that its inner
/// expression can be walked from a work stack instead of a recursive call.
/// A link's inner expression is the object, callee or tag its `walk_*`
/// visits first.
#[derive(Clone, Copy)]
pub(crate) struct Wrapper<'a, 'b> {
    pub(crate) kind: AstKind<'a>,
    pub(crate) inner: &'b Expression<'a>,
    pub(crate) slot: Slot<'a, 'b>,
}

/// The wrappers the work stack splits, one row each: the `visit_*` and
/// `walk_*` methods, the node, the field that holds its inner expression,
/// the `Wrapper` constructor, and the `Slot` its `walk_*` visits beside the
/// inner expression. The rows go to the macro named in parentheses, after
/// the remaining tokens in brackets, so the constructors, the split, the
/// inner-expression check and `walk_wrapper_runs!` all list the same kinds.
/// Each row binds its own node name for its slot, since a name the consumer
/// writes cannot reach an expression written here.
///
/// These are the wrappers `Expression::get_inner_expression` unwraps, so
/// they can sit between two binary nodes. An instantiation cannot, but the
/// parser builds a run such as `x<<T>() => T><<T>() => T>` in a loop too.
macro_rules! wrapper_kinds {
    (($($consumer:tt)+) $($context:tt)*) => {
        $($consumer)+! { [$($context)*]
            visit_parenthesized_expression, walk_parenthesized_expression,
                ParenthesizedExpression, expression, parenthesized, n => Slot::None;
            visit_ts_non_null_expression, walk_ts_non_null_expression,
                TSNonNullExpression, expression, non_null, n => Slot::None;
            visit_ts_as_expression, walk_ts_as_expression,
                TSAsExpression, expression, as_cast, n => Slot::Tail(&n.type_annotation);
            visit_ts_satisfies_expression, walk_ts_satisfies_expression,
                TSSatisfiesExpression, expression, satisfies, n => Slot::Tail(&n.type_annotation);
            visit_ts_type_assertion, walk_ts_type_assertion,
                TSTypeAssertion, expression, assertion, n => Slot::Lead(&n.type_annotation);
            visit_ts_instantiation_expression, walk_ts_instantiation_expression,
                TSInstantiationExpression, expression, instantiation,
                n => Slot::TypeArguments(&n.type_arguments);
        }
    };
}
pub(crate) use wrapper_kinds;

/// The member, call and tagged-template links the parser builds in a loop,
/// as in `x.p().q[0]`, which nest one node per link. The rows have the shape
/// of `wrapper_kinds!`, with the object, callee or tag as the inner
/// expression.
macro_rules! link_kinds {
    (($($consumer:tt)+) $($context:tt)*) => {
        $($consumer)+! { [$($context)*]
            visit_static_member_expression, walk_static_member_expression,
                StaticMemberExpression, object, static_member, n => Slot::Property(&n.property);
            visit_computed_member_expression, walk_computed_member_expression,
                ComputedMemberExpression, object, computed_member, n => Slot::Subscript(&n.expression);
            visit_private_field_expression, walk_private_field_expression,
                PrivateFieldExpression, object, private_field, n => Slot::Field(&n.field);
            visit_call_expression, walk_call_expression,
                CallExpression, callee, call,
                n => Slot::Arguments(n.type_arguments.as_deref(), &n.arguments);
            visit_tagged_template_expression, walk_tagged_template_expression,
                TaggedTemplateExpression, tag, tagged_template,
                n => Slot::Quasi(n.type_arguments.as_deref(), &n.quasi);
        }
    };
}
pub(crate) use link_kinds;

/// The consumer of `wrapper_kinds!` and `link_kinds!` for this module: the
/// constructors, and the two matches over every kind, chosen by the first
/// context token.
macro_rules! wrapper_parts {
    ([constructors] $($visit:ident, $walk:ident, $node:ident, $inner:ident, $new:ident, $n:ident => $slot:expr;)*) => {
        impl<'a, 'b> Wrapper<'a, 'b> {$(
            pub(crate) fn $new<V: Visit<'a>>(
                visitor: &V,
                $n: &'b $node<'a>,
            ) -> Self {
                Self {
                    kind: AstKind::$node(visitor.alloc($n)),
                    inner: &$n.$inner,
                    slot: $slot,
                }
            }
        )*}
    };
    ([split $visitor:ident $expr:ident] $($visit:ident, $walk:ident, $node:ident, $inner:ident, $new:ident, $n:ident => $slot:expr;)*) => {
        match $expr {
            $(Expression::$node(n) => Some(Wrapper::$new($visitor, n)),)*
            _ => None,
        }
    };
    ([inner $expr:ident] $($visit:ident, $walk:ident, $node:ident, $inner:ident, $new:ident, $n:ident => $slot:expr;)*) => {
        match $expr {
            $(Expression::$node(n) => Some(&n.$inner),)*
            _ => None,
        }
    };
}

wrapper_kinds!((wrapper_parts) constructors);
link_kinds!((wrapper_parts) constructors);

/// The link `expr` is, split for the work stack.
pub(crate) fn chain_link<'a, 'b, V: Visit<'a>>(
    visitor: &V,
    expr: &'b Expression<'a>,
) -> Option<Wrapper<'a, 'b>> {
    link_kinds!((wrapper_parts) split visitor expr)
}

/// The object, callee or tag of `expr` when `expr` is one of the links
/// `chain_link` splits.
pub(crate) fn link_head<'a, 'b>(expr: &'b Expression<'a>) -> Option<&'b Expression<'a>> {
    link_kinds!((wrapper_parts) inner expr)
}

/// Oxc parses `T[][]`, `T['k']['k']`, `T!!` and `T?` in a loop but nests one
/// node per suffix, so a recursive walk can exhaust the stack on valid input.
/// This walks the suffixes in a loop, without entering their nodes, then the
/// type they apply to.
pub(crate) fn walk_type_suffixes<'a, V: Visit<'a>>(
    visitor: &mut V,
    mut ty: &TSType<'a>,
) {
    loop {
        match ty {
            TSType::TSArrayType(array) => ty = &array.element_type,
            TSType::JSDocNonNullableType(inner) => ty = &inner.type_annotation,
            TSType::JSDocNullableType(inner) => ty = &inner.type_annotation,
            TSType::TSIndexedAccessType(access) => {
                visitor.visit_ts_type(&access.index_type);
                ty = &access.object_type;
            },
            _ => break walk::walk_ts_type(visitor, ty),
        }
    }
}

/// The wrapper or link `expr` is, split for the work stack.
pub(crate) fn stack_wrapper<'a, 'b, V: Visit<'a>>(
    visitor: &V,
    expr: &'b Expression<'a>,
) -> Option<Wrapper<'a, 'b>> {
    wrapper_kinds!((wrapper_parts) split visitor expr).or_else(|| chain_link(visitor, expr))
}

/// The expression inside `expr` when `expr` is one of the wrappers or links
/// `stack_wrapper` splits.
fn stack_wrapper_inner<'a, 'b>(expr: &'b Expression<'a>) -> Option<&'b Expression<'a>> {
    wrapper_kinds!((wrapper_parts) inner expr).or_else(|| link_head(expr))
}

/// One entry of the work stack that `visit_binary_chain` and
/// `walk_wrapper_run` share. The duplicate normalizer keeps a `Step` of its
/// own, which also tags chain nodes.
enum Step<'a, 'b> {
    /// An expression still to walk.
    Operand(&'b Expression<'a>),
    /// A wrapper whose inner expression has been walked.
    Leave(Wrapper<'a, 'b>),
}

/// Does what the wrapper's `walk_*` does before its inner expression, and
/// queues the inner expression and the rest.
fn enter_wrapper<'a, 'b, V: Visit<'a>>(
    visitor: &mut V,
    wrapper: Wrapper<'a, 'b>,
    work: &mut Vec<Step<'a, 'b>>,
) {
    visitor.enter_node(wrapper.kind);
    visitor.visit_span(&wrapper.kind.span());
    if let Slot::Lead(annotation) = wrapper.slot {
        visitor.visit_ts_type(annotation);
    }
    let inner = wrapper.inner;
    work.push(Step::Leave(wrapper));
    work.push(Step::Operand(inner));
}

/// Does what the wrapper's `walk_*` does after its inner expression.
fn leave_wrapper<'a, V: Visit<'a>>(
    visitor: &mut V,
    wrapper: &Wrapper<'a, '_>,
) {
    wrapper.slot.visit_after(visitor);
    visitor.leave_node(wrapper.kind);
}

/// Walks the queued steps until the stack is empty. A binary node is split
/// into its operands and a wrapper into its parts, and any other expression
/// goes to `visit_expression`, which recurses only through its own
/// structure.
fn drain_steps<'a, 'b, V: Visit<'a>>(
    visitor: &mut V,
    work: &mut Vec<Step<'a, 'b>>,
) {
    while let Some(step) = work.pop() {
        match step {
            // A stack pops in reverse, so the left operand is pushed last.
            Step::Operand(Expression::BinaryExpression(child)) => {
                work.push(Step::Operand(&child.right));
                work.push(Step::Operand(&child.left));
            },
            Step::Operand(expr) => match stack_wrapper(visitor, expr) {
                Some(wrapper) => enter_wrapper(visitor, wrapper, work),
                None => visitor.visit_expression(expr),
            },
            Step::Leave(wrapper) => leave_wrapper(visitor, &wrapper),
        }
    }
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
/// chain node, so it walks chains itself. A wrapper among the operands does
/// not get its own `visit_*`, so a visitor reaches this through
/// `walk_wrapper_runs!`, which hooks both.
pub(crate) fn visit_binary_chain<'a, V: Visit<'a>>(
    visitor: &mut V,
    root: &BinaryExpression<'a>,
) {
    drain_steps(
        visitor,
        &mut vec![Step::Operand(&root.right), Step::Operand(&root.left)],
    );
}

/// Whether a wrapper or link around `inner` starts a run of at least three
/// wrappers and links. In a debug build the stack path's frames cost more
/// than two wrappers' recursion and less than three's, so a shorter run,
/// such as `x.p!` inside each level of `f(f(x.p!))`, takes the default walk.
pub(crate) fn starts_wrapper_run(inner: &Expression<'_>) -> bool {
    stack_wrapper_inner(inner).is_some_and(|next| stack_wrapper_inner(next).is_some())
}

/// Walks `node` as its `walk_*` would, with the run of wrappers and links
/// below it and any binary chain inside that run on the chain stack. The
/// split is built here rather than by the caller, so that the caller's frame
/// stays as small as the default walk's, which also holds only if this is
/// never inlined into it.
#[inline(never)]
pub(crate) fn walk_wrapper_run<'a: 'b, 'b, V: Visit<'a>, N>(
    visitor: &mut V,
    node: &'b N,
    split: impl FnOnce(&V, &'b N) -> Wrapper<'a, 'b>,
) {
    #[cfg(test)]
    stack_walks::count(&stack_walks::WRAPPER_RUNS);
    let mut work = Vec::new();
    let wrapper = split(visitor, node);
    enter_wrapper(visitor, wrapper, &mut work);
    drain_steps(visitor, &mut work);
}

/// The `visit_*` methods of the nodes in `wrapper_kinds!` and `link_kinds!`
/// and `visit_binary_expression`, for a visitor that walks binary chains on
/// the work stack. Oxc parses a postfix `!`, `as`, `satisfies`, an
/// instantiation, a member access, a call and a tagged template in a loop,
/// so `x!!!...` or `x.p.p.p...` can nest deeper than a recursive walk
/// survives. The outermost node of a run dispatches here, and the nodes
/// below it ride the chain stack: they get `enter_node`, `leave_node` and
/// the visits of their other parts, but not their own `visit_*`. A visitor
/// that expands this macro cannot also override one of these methods, since
/// the compiler rejects the second definition. The nodes below the outermost
/// also skip `visit_expression`, and a member link `visit_member_expression`,
/// which the default walk passes each of them through, so an override of
/// either misses them.
///
/// Hooking these nodes rather than `visit_expression` keeps every other
/// expression's frame as small as the default walk's, so any check added to
/// `visit_expression` would lower the depth that a recursion through other
/// expressions can reach. For the same reason a short run takes the default
/// walk, as `starts_wrapper_run` explains.
macro_rules! walk_wrapper_runs {
    ([visits $lt:lifetime] $($visit:ident, $walk:ident, $node:ident, $inner:ident, $new:ident, $n:ident => $slot:expr;)*) => {$(
        fn $visit(
            &mut self,
            it: &oxc_ast::ast::$node<$lt>,
        ) {
            if $crate::analyze::starts_wrapper_run(&it.$inner) {
                $crate::analyze::walk_wrapper_run(self, it, $crate::analyze::Wrapper::$new);
            } else {
                oxc_ast_visit::walk::$walk(self, it);
            }
        }
    )*};
    ($lt:lifetime) => {
        $crate::analyze::wrapper_kinds!(($crate::analyze::walk_wrapper_runs) visits $lt);
        $crate::analyze::link_kinds!(($crate::analyze::walk_wrapper_runs) visits $lt);

        fn visit_binary_expression(
            &mut self,
            root: &oxc_ast::ast::BinaryExpression<$lt>,
        ) {
            $crate::analyze::visit_binary_chain(self, root);
        }
    };
}
pub(crate) use walk_wrapper_runs;

/// How often this thread entered each stack walk, so that tests can tell
/// which runs took it. A test reads them on the thread that walked.
#[cfg(test)]
pub(crate) mod stack_walks {
    use std::cell::Cell;
    use std::thread::LocalKey;

    thread_local! {
        pub(crate) static WRAPPER_RUNS: Cell<usize> = const { Cell::new(0) };
        pub(crate) static LINK_RUNS: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn count(walks: &'static LocalKey<Cell<usize>>) {
        walks.with(|n| n.set(n.get() + 1));
    }

    /// Runs `walk` and returns how often it entered `walk_wrapper_run` and
    /// `walk_links`.
    pub(crate) fn during(walk: impl FnOnce()) -> (usize, usize) {
        WRAPPER_RUNS.set(0);
        LINK_RUNS.set(0);
        walk();
        (WRAPPER_RUNS.get(), LINK_RUNS.get())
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

    walk_wrapper_runs!('a);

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

/// Sources the walk tests here and in the duplicate normalizer share.
#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) const MIXED_RUN: usize = 4;

    /// Wrapper runs the parser builds in a loop, each with `depth` wrappers:
    /// postfix `!`, `as`, `satisfies`, instantiations, and at `MIXED_RUN` a
    /// mixed run of `depth / 3` `!`s, as many instantiations and casts for the
    /// rest. The mixed run puts its `!`s first, since a `!` after a cast's type
    /// parses as a postfix type operator, which
    /// `tests::a_mixed_wrapper_run_nests_every_kind_on_the_expression` checks.
    pub(crate) fn deep_wrapper_runs(depth: usize) -> [String; 5] {
        let third = depth / 3;
        let casts: String = [" as number", " satisfies number"]
            .into_iter()
            .cycle()
            .take(depth - 2 * third)
            .collect();
        [
            "!".repeat(depth),
            " as number".repeat(depth),
            " satisfies number".repeat(depth),
            "<<T>()=>T>".repeat(depth),
            format!("{}{}{casts}", "!".repeat(third), "<<T>()=>T>".repeat(third)),
        ]
    }

    /// Member, call, index, optional and tagged-template chains of `depth`
    /// links, and last a mixed chain of `depth` links and `!`s.
    /// The mixed chain opens with `depth / 6` tagged templates, each followed by
    /// a `!`, since a template after `?.` does not parse, and cycles through
    /// `.p ! () [0] ! ?.p` for the rest, so about two in five of its nodes are
    /// `!`s. `tests::the_deep_runs_and_chains_have_the_checked_shapes` pins every
    /// entry.
    pub(crate) fn deep_link_chains(depth: usize) -> [String; 6] {
        let pairs = depth / 6;
        let links: String = [".p", "!", "()", "[0]", "!", "?.p"]
            .into_iter()
            .cycle()
            .take(depth - 2 * pairs)
            .collect();
        [
            ".p".repeat(depth),
            "()".repeat(depth),
            "[0]".repeat(depth),
            "?.p".repeat(depth),
            "`a`".repeat(depth),
            format!("{}{links}", "`a`!".repeat(pairs)),
        ]
    }

    /// A class method, so that a private field such as `x.#a` parses.
    pub(crate) fn in_method(expression: &str) -> String {
        format!("class C {{ #a; #b; #c; #d; #e; #p; m(x) {{ return {expression} }} }}")
    }

    /// Each kind of link with every part its walk visits after the head,
    /// reached through each way into a member, call or tagged template.
    pub(crate) const LINK_ENTRIES: [&str; 14] = [
        "x.a<T>(b, ...c).g<V>`h${i}j`.d?.<U>(e)?.[f + 1].#p",
        "x.a.a.a.a = 1",
        "x.a.a.a.a++",
        "delete x.a.a.a.a",
        "x?.a.a.a.a!",
        "x?.a()?.().b",
        "new x.a.a.a.a(b)",
        "new (x.a.a.a())()",
        "({ [x.a.a.a]: x.b.b.b })",
        "x.a.a.a`t${y.b.b.b}`",
        "x.a.a.a[y.b.b.b]",
        "a + x.a.a.a.b + y()()()",
        "(x.a.a.a)!.b.c",
        "[x.a.a.a] = [y.b.b.b]",
    ];

    pub(crate) fn wrapper_sources() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::strategy::Strategy as _;
        let leaf = proptest::sample::select(vec![
            ("a", true),
            ("f()", true),
            ("1", false),
            ("\"s\"", true),
            ("g(() => 1)", true),
            ("(a + b)", true),
            ("(a && b)", true),
            ("(f<number>)", true),
        ])
        .prop_map(|(leaf, postfix)| (String::from(leaf), postfix, false));
        let wrap = proptest::sample::select((0_u8..=15).collect::<Vec<_>>());
        (leaf, proptest::collection::vec(wrap, 1..16))
            .prop_map(|(leaf, wraps)| wraps.into_iter().fold(leaf, wrapped).0)
    }

    /// Wraps an expression, kept as `(source, postfix, optional)`: whether a
    /// link can follow without parentheses, and whether it ends an optional
    /// chain, which a tagged template, codes 12 and 13, cannot follow.
    pub(crate) fn wrapped(
        (inner, postfix, optional): (String, bool, bool),
        wrap: u8,
    ) -> (String, bool, bool) {
        let chained = postfix && !(optional && matches!(wrap, 12 | 13));
        let head = if chained {
            inner.clone()
        } else {
            format!("({inner})")
        };
        let link = |tail: &str, starts: bool| {
            (format!("{head}{tail}"), true, starts || chained && optional)
        };
        match wrap {
            0 => (format!("({inner})!"), true, false),
            1 => (format!("{inner} as A"), false, false),
            2 => (format!("{inner} satisfies B"), false, false),
            3 => (format!("<C>({inner})"), false, false),
            4 => (format!("({inner})<<T>()=>T>"), false, false),
            5 => (format!("({inner})"), true, false),
            6 => link(".p", false),
            7 => link("[i + 1]", false),
            8 => link("(a, ...b)", false),
            9 => link("<T>(a)", false),
            10 => link("?.p", true),
            11 => link("?.(a)", true),
            12 => link("`t${a}u`", false),
            13 => link("<T>`t`", false),
            14 => link(".#p", false),
            _ => link("?.[a]", true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    /// Analyzes on the caller's stack, which `analyze` does not use.
    fn here(source: &str) -> FileAnalysis {
        let (file, _) = analyze_here(
            Path::new("chain.ts"),
            source.as_bytes(),
            Mode::Ordinary,
            true,
        )
        .unwrap();
        assert_eq!(
            file.status,
            FileStatus::Clean,
            "{}",
            &source[..source.len().min(60)]
        );
        file
    }

    #[test]
    fn long_chains_are_walked_on_a_test_thread_stack() {
        // The callback sits at the innermost operand or head, so its row
        // only appears when the whole chain was descended, by the scoring
        // walks and the duplicate normalizer alike.
        let mut sources = vec![format!(
            "function f(x) {{ return g(() => 1){} }}",
            " && x".repeat(200_000)
        )];
        for operand in [" + x", " as number + x", " satisfies number + x"] {
            sources.push(format!(
                "function f(x) {{ return g(() => 1){} }}",
                operand.repeat(200_000)
            ));
        }
        sources.push(format!(
            "function f(x) {{ return a + g(() => 1){} }}",
            "!".repeat(200_000)
        ));
        for run in deep_wrapper_runs(200_000)
            .into_iter()
            .chain(deep_link_chains(200_000))
        {
            sources.push(format!("function f(x) {{ return g(() => 1){run} }}"));
        }
        for source in sources {
            let file = here(&source);
            let names: Vec<_> = file.rows.iter().map(|row| row.name.as_str()).collect();
            assert_eq!(names.len(), 2, "{}: {names:?}", &source[..60]);
        }
    }

    #[test]
    fn long_type_chains_are_walked_on_a_test_thread_stack() {
        let count = 100_000;
        let path = ".B".repeat(count);
        for declaration in [
            format!("type T = string{};", "[]".repeat(count)),
            format!("type U = A{};", "['k']".repeat(count)),
            format!("type V = A{path};"),
            format!("type Q = typeof a{path};"),
            format!("class C implements A{path} {{}}"),
            format!("type I = import(\"m\").A{path};"),
            format!("type N = string{}?;", "!".repeat(count)),
            format!("function g(x: T{}) {{}}", "[]".repeat(count)),
        ] {
            let source = format!("{declaration}\nfunction f() {{ return 1 }}");
            assert!(
                here(&source).rows.iter().any(|row| row.name == "f"),
                "{}",
                &source[..40]
            );
        }
    }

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
    fn naming_examines_each_site_a_bounded_number_of_times_in_long_chains_and_wide_elements() {
        let attributes = |count| {
            use std::fmt::Write as _;
            let mut element = String::from("export const r = <A");
            for i in 0..count {
                write!(element, " a{i}={{() => 1}}").unwrap();
            }
            element + "/>;"
        };
        let chain = |link: &str, count| format!("export const r = f{};", link.repeat(count));
        for (path, source, functions) in [
            ("chain.ts", chain("(() => 1)", 2_000), 2_000),
            ("chain.ts", chain("(() => 1)", 8_000), 8_000),
            ("chain.ts", chain(".m(() => 1)", 4_000), 4_000),
            ("element.tsx", attributes(4_000), 4_000),
        ] {
            let mut rows = 0;
            let checks = crate::names::site_checks::during(|| {
                let (file, _) =
                    analyze_here(Path::new(path), source.as_bytes(), Mode::Ordinary, false)
                        .unwrap();
                rows = file.rows.len();
            });
            let shape = &source[..40];
            assert_eq!(rows, functions, "{shape}");
            assert!(
                (functions..=32 * functions).contains(&checks),
                "{shape}: {checks} site checks"
            );
        }
    }

    #[test]
    fn a_wide_call_without_callbacks_examines_each_argument_a_bounded_number_of_times() {
        let arguments = 20_000;
        let source = format!("f({});", vec!["0"; arguments].join(", "));
        let checks = crate::names::site_checks::during(|| {
            analyze_here(
                Path::new("wide.ts"),
                source.as_bytes(),
                Mode::Ordinary,
                false,
            )
            .unwrap();
        });
        assert!(
            (arguments..=8 * arguments).contains(&checks),
            "{checks} site checks"
        );
    }

    #[test]
    fn each_attribute_callback_takes_its_own_attribute_name() {
        let source = r#"export const v = <A onA={() => 1} title="t" on:b={() => 2}>{() => 3}<B c={() => 4}/></A>;"#;
        assert_eq!(
            cross_checked_names("element.tsx", source),
            ["v::<A onA>", "v::<A on%3Ab>", "v::<A children>", "v::<B c>"]
        );
    }

    fn cross_checked_names(
        path: &str,
        source: &str,
    ) -> Vec<String> {
        let mut names = Vec::new();
        let compared = crate::names::site_checks::cross_checked(|| {
            let (file, _) =
                analyze_here(Path::new(path), source.as_bytes(), Mode::Ordinary, false).unwrap();
            assert_eq!(
                file.status,
                FileStatus::Clean,
                "{source}: {:?}",
                file.warnings
            );
            names = file.rows.into_iter().map(|row| row.name).collect();
        });
        assert!(
            compared > 0 && compared >= names.len(),
            "{compared} names compared: {source}"
        );
        names
    }

    #[test]
    fn the_naming_tables_name_alike_with_and_without_the_site_index() {
        for (path, table) in [
            (
                "fixture.tsx",
                include_str!("../tests/fixtures/names-compatibility.tsv"),
            ),
            (
                "fixture.ts",
                include_str!("../tests/fixtures/names-edges.tsv"),
            ),
        ] {
            for line in table.lines() {
                let mut cells = line.split('\t');
                let source = cells.next().unwrap();
                let expected: Vec<_> = cells.collect();
                assert_eq!(cross_checked_names(path, source), expected, "{source}");
            }
        }
    }

    /// Expressions that open every kind of naming site, nested in each other.
    fn naming_expression() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let leaf = prop::sample::select(vec![
            "x",
            "1",
            "'k'",
            "() => 1",
            "function () {}",
            "function named() {}",
            "class {}",
            "<b/>",
        ])
        .prop_map(String::from);
        leaf.prop_recursive(5, 64, 3, |inner| {
            let args = || prop::collection::vec(inner.clone(), 0..3).prop_map(|a| a.join(", "));
            prop_oneof![
                inner.clone().prop_map(|e| format!("() => {e}")),
                inner.clone().prop_map(|e| format!("() => ({e})")),
                inner
                    .clone()
                    .prop_map(|e| format!("function () {{ return {e} }}")),
                inner.clone().prop_map(|e| format!("({e})")),
                inner.clone().prop_map(|e| format!("({e}) as any")),
                inner.clone().prop_map(|e| format!("({e})!")),
                (inner.clone(), args()).prop_map(|(c, a)| format!("({c})({a})")),
                (inner.clone(), args()).prop_map(|(c, a)| format!("({c}).m({a})")),
                args().prop_map(|a| format!("f({a})")),
                args().prop_map(|a| format!("o.p[k](...[{a}])")),
                args().prop_map(|a| format!("new C({a})")),
                inner.clone().prop_map(|e| format!("(v = {e})")),
                inner.clone().prop_map(|e| format!("(o.w ??= {e})")),
                (inner.clone(), inner.clone())
                    .prop_map(|(a, b)| format!("({{ k: {a}, m() {{ return {b} }}, [k]: {a} }})")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!(
                    "({{ get g() {{ return {a} }}, set s(v) {{ v = {b} }} }})"
                )),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!(
                    "<A a={{{a}}} s=\"t\" b={{{b}}}>{{{a}}}<B c={{{b}}}/></A>"
                )),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("<>{{{a}}}{{{b}}}</>")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("tag`${{{a}}}-${{{b}}}`")),
                inner.clone().prop_map(|e| format!("import({e})")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!(
                    "(class {{ p = {a}; static s = {b}; m() {{ return {a} }} }})"
                )),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(x ? ({a}) : ({b}))")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(({a}) && ({b}))")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(({a}) + ({b}))")),
                (inner.clone(), inner).prop_map(|(a, b)| format!("[{a}, ...[{b}]]")),
            ]
        })
    }

    fn naming_statement() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        (0..8usize, naming_expression()).prop_map(|(kind, e)| match kind {
            0 => format!("const v = {e};"),
            1 => format!("o.w = {e};"),
            2 => format!("function d(p = {e}) {{ return {e} }}"),
            3 => format!("class K {{ m = {e}; constructor() {{ f({e}) }} }}"),
            4 => format!("let {{ k = {e} }} = o;"),
            5 => format!("({{ k: o.w = {e} }} = o);"),
            6 => format!("f({e});"),
            _ => format!("export const [a = {e}] = o;"),
        })
    }

    proptest::proptest! {
        #[test]
        fn generated_sources_name_alike_with_and_without_the_site_index(
            statements in proptest::collection::vec(naming_statement(), 1..4),
            default in proptest::option::of(naming_expression()),
        ) {
            // A fixed function keeps every case comparing at least one name.
            let mut source = format!("{}\nconst probe = () => 1;", statements.join("\n"));
            if let Some(value) = default {
                source = format!("{source}\nexport default {value};");
            }
            cross_checked_names("generated.tsx", &source);
        }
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
        chains: usize,
        depth: usize,
        /// Deepest nesting of the chain walk. Wrappers that ride the stack
        /// keep it at 1; one handed back to the recursive walk raises it.
        deepest: usize,
        expression_depth: usize,
        /// Deepest nesting of `visit_expression`, which a wrapper run walked
        /// on the stack leaves at its leaf's depth.
        deepest_expression: usize,
        /// Set by a binary node's `enter_node`, so that the `visit_span` the
        /// recursive walk makes next goes unrecorded: the chain walk makes
        /// neither call for a binary node.
        binary_span: bool,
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

    /// Oxc's recursive walk.
    #[derive(Default)]
    struct Recursive(Trace);

    /// The walk of the production visitors, through the same macro.
    #[derive(Default)]
    struct Iterative(Trace);

    macro_rules! trace_visit {
        ($visitor:ident $(, $wrapper_runs:ident)?) => {
            impl<'a> Visit<'a> for $visitor {
                fn enter_node(
                    &mut self,
                    kind: AstKind<'a>,
                ) {
                    if matches!(kind, AstKind::BinaryExpression(_)) {
                        self.0.binary_span = true;
                    } else {
                        self.0.record("enter", kind.span());
                    }
                }

                fn visit_span(
                    &mut self,
                    span: &Span,
                ) {
                    if !std::mem::take(&mut self.0.binary_span) {
                        self.0.record("span", *span);
                    }
                }

                fn leave_node(
                    &mut self,
                    kind: AstKind<'a>,
                ) {
                    if !matches!(kind, AstKind::BinaryExpression(_)) {
                        self.0.record("leave", kind.span());
                    }
                }

                fn visit_ts_type(
                    &mut self,
                    ty: &TSType<'a>,
                ) {
                    self.0.record("type", ty.span());
                    walk::walk_ts_type(self, ty);
                }

                fn visit_ts_type_parameter_instantiation(
                    &mut self,
                    arguments: &TSTypeParameterInstantiation<'a>,
                ) {
                    self.0.record("arguments", arguments.span);
                    walk::walk_ts_type_parameter_instantiation(self, arguments);
                }

                /// Counts binary nodes here rather than in
                /// `visit_binary_expression`, which `walk_wrapper_runs!`
                /// defines for the iterative walk. The chain walk never
                /// passes a chain node to `visit_expression`, so `deepest`
                /// still counts the nested entries into a chain.
                fn visit_expression(
                    &mut self,
                    expr: &Expression<'a>,
                ) {
                    let binary = matches!(expr, Expression::BinaryExpression(_));
                    let trace = &mut self.0;
                    trace.expression_depth += 1;
                    trace.deepest_expression = trace.deepest_expression.max(trace.expression_depth);
                    if binary {
                        trace.chains += 1;
                        trace.depth += 1;
                        trace.deepest = trace.deepest.max(trace.depth);
                    }
                    walk::walk_expression(self, expr);
                    self.0.expression_depth -= 1;
                    if binary {
                        self.0.depth -= 1;
                    }
                }

                $($wrapper_runs!('a);)?
            }
        };
    }

    trace_visit!(Recursive);
    trace_visit!(Iterative, walk_wrapper_runs);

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
        if iterative {
            let mut visitor = Iterative::default();
            visitor.visit_program(&parsed.program);
            visitor.0
        } else {
            let mut visitor = Recursive::default();
            visitor.visit_program(&parsed.program);
            visitor.0
        }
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

    /// Five wrappers in a run, so a kind the walk hands back to recursion
    /// shows up as a deeper `visit_expression`.
    #[test]
    fn a_wrapper_run_outside_a_chain_rides_the_stack() {
        for run in [
            "x!!!!!",
            "x as A as B as C as D as E",
            "x satisfies A satisfies B satisfies C satisfies D satisfies E",
            "<A><B><C><D><E>x",
            "x<<T>()=>T><<T>()=>T><<T>()=>T><<T>()=>T><<T>()=>T>",
            "(((((x)))))",
            "((x! as A)! satisfies B)!",
            "(a + b)!!!!!",
            "x.a.b.c.d.e",
            "x.#a.#b.#c.#d.#e",
            "x(a)(b)(c)(d)(e)",
            "x[a][b][c][d][e]",
            "x?.a?.b?.c?.d?.e",
            "x`a``b``c``d``e`",
            "x.a!(b)![c]!`d`.#e",
        ] {
            let source = in_method(run);
            let recursive = traced(&source, false);
            let iterative = traced(&source, true);
            assert_eq!(recursive.events, iterative.events, "{source}");
            assert!(recursive.deepest_expression > 5, "{source}");
            assert_eq!(iterative.deepest_expression, 2, "{source}");
        }
    }

    #[test]
    fn a_link_run_matches_the_recursive_walk_from_every_entry() {
        for expression in LINK_ENTRIES {
            let source = in_method(expression);
            assert_eq!(
                traced(&source, false).events,
                traced(&source, true).events,
                "{source}"
            );
        }
    }

    fn parsed_expression<'a>(
        arena: &'a Allocator,
        source: &str,
    ) -> &'a Expression<'a> {
        let source = arena.alloc_str(&format!("{source};"));
        let parsed = Parser::new(arena, source, SourceType::ts()).parse();
        assert!(parsed.diagnostics.is_empty(), "{source}");
        let program = arena.alloc(parsed.program);
        let [Statement::ExpressionStatement(statement)] = program.body.as_slice() else {
            panic!("{source}");
        };
        &statement.expression
    }

    /// The trace comparisons mean nothing if the walks under test skip the
    /// stack, and `only_a_run_of_three_wrappers_takes_the_stack` checks the
    /// run test but not that the visitors consult it. `here` runs every
    /// visitor that expands `walk_wrapper_runs!` and the normalizer's.
    #[test]
    fn only_a_run_of_three_enters_the_stack_walks() {
        let walks = |source: &str| {
            stack_walks::during(|| {
                here(&in_method(source));
            })
        };
        let reference = |source: &str| {
            stack_walks::during(|| {
                traced(&in_method(source), false);
            })
        };
        for (two, three) in [
            ("x.p.p", "x.p.p.p"),
            ("x()()", "x()()()"),
            ("x`a``a`", "x`a``a``a`"),
            ("x.#p.#p", "x.#p.#p.#p"),
        ] {
            assert_eq!(walks(two), (0, 0), "{two}");
            assert_eq!(reference(three), (0, 0), "{three}");
            let (wrapper_runs, link_runs) = walks(three);
            assert!(wrapper_runs > 0 && link_runs > 0, "{three}");
        }
        for (two, three) in [("x!!", "x!!!"), ("x.p!", "x.p!.p"), ("(x)!", "((x)!)!")] {
            assert_eq!(walks(two), (0, 0), "{two}");
            assert_eq!(reference(three), (0, 0), "{three}");
            assert!(walks(three).0 > 0, "{three}");
        }
    }

    /// The macro's `visit_*` methods pass the wrapper's inner expression.
    #[test]
    fn only_a_run_of_three_wrappers_takes_the_stack() {
        let arena = Allocator::default();
        let heads = |source: &str| {
            let inner = stack_wrapper_inner(parsed_expression(&arena, source)).unwrap();
            starts_wrapper_run(inner)
        };
        for (two, three) in [
            ("x.p.p", "x.p.p.p"),
            ("x()()", "x()()()"),
            ("x[0][0]", "x[0][0][0]"),
            ("x`a``a`", "x`a``a``a`"),
            ("x.p!", "x.p!.p"),
            ("x!!", "x!!!"),
            ("((x))", "(((x)))"),
            ("x as A as A", "x as A as A as A"),
            (
                "x satisfies A satisfies A",
                "x satisfies A satisfies A satisfies A",
            ),
            ("<A><A>x", "<A><A><A>x"),
            ("x<<T>()=>T><<T>()=>T>", "x<<T>()=>T><<T>()=>T><<T>()=>T>"),
        ] {
            assert!(!heads(two), "{two}");
            assert!(heads(three), "{three}");
        }
        assert!(!heads("x!"));
        assert!(!heads("x.p"));
        assert!(!heads("f(x.p.p).p"));
        assert!(heads("x.p!!!"));
    }

    #[test]
    fn the_wrapper_split_and_the_run_check_agree_on_the_inner_expression() {
        let arena = Allocator::default();
        let visitor = Recursive::default();
        for source in [
            "x!",
            "(x)",
            "x as A",
            "x satisfies A",
            "<A>x",
            "x<<T>()=>T>",
            "x.p",
            "x[0]",
            "x()",
            "x`a`",
            "x",
            "x?.p",
            "new x()",
            "a + b",
        ] {
            let expr = parsed_expression(&arena, source);
            let split = stack_wrapper(&visitor, expr).map(|wrapper| wrapper.inner);
            let inner = stack_wrapper_inner(expr);
            assert_eq!(split.is_some(), inner.is_some(), "{source}");
            if let (Some(split), Some(inner)) = (split, inner) {
                assert!(std::ptr::eq(split, inner), "{source}");
            }
        }
    }

    fn wrapper_kinds(source: &str) -> Vec<&'static str> {
        let arena = Allocator::default();
        let parsed = Parser::new(&arena, source, SourceType::ts()).parse();
        assert!(parsed.diagnostics.is_empty(), "{source}");
        let [Statement::ExpressionStatement(statement)] = parsed.program.body.as_slice() else {
            panic!("{source}");
        };
        let mut kinds = Vec::new();
        let mut expr = &statement.expression;
        loop {
            let (kind, inner) = match expr {
                Expression::TSNonNullExpression(n) => ("!", &n.expression),
                Expression::TSInstantiationExpression(n) => ("<>", &n.expression),
                Expression::TSAsExpression(n) => ("as", &n.expression),
                Expression::TSSatisfiesExpression(n) => ("satisfies", &n.expression),
                Expression::Identifier(_) => return kinds,
                _ => panic!("{source}"),
            };
            kinds.push(kind);
            expr = inner;
        }
    }

    /// `tests/common` builds the same runs and chains for the integration
    /// tests, and `analysis::the_deep_runs_and_chains_have_the_checked_shapes`
    /// pins them to these literals too.
    #[test]
    fn the_deep_runs_and_chains_have_the_checked_shapes() {
        assert_eq!(
            deep_wrapper_runs(7),
            [
                "!!!!!!!",
                " as number as number as number as number as number as number as number",
                " satisfies number satisfies number satisfies number satisfies number \
                 satisfies number satisfies number satisfies number",
                "<<T>()=>T><<T>()=>T><<T>()=>T><<T>()=>T><<T>()=>T><<T>()=>T><<T>()=>T>",
                "!!<<T>()=>T><<T>()=>T> as number satisfies number as number",
            ]
        );
        assert_eq!(
            deep_link_chains(14),
            [
                ".p.p.p.p.p.p.p.p.p.p.p.p.p.p",
                "()()()()()()()()()()()()()()",
                "[0][0][0][0][0][0][0][0][0][0][0][0][0][0]",
                "?.p?.p?.p?.p?.p?.p?.p?.p?.p?.p?.p?.p?.p?.p",
                "`a``a``a``a``a``a``a``a``a``a``a``a``a``a`",
                "`a`!`a`!.p!()[0]!?.p.p!()[0]",
            ]
        );
    }

    #[test]
    fn a_mixed_wrapper_run_nests_every_kind_on_the_expression() {
        let mixed = &deep_wrapper_runs(7)[MIXED_RUN];
        assert_eq!(
            wrapper_kinds(&format!("x{mixed};")),
            ["as", "satisfies", "as", "<>", "<>", "!", "!"]
        );
        // Repeating `! as T satisfies T` makes every `!` after the first a
        // postfix type operator on `T`.
        assert_eq!(
            wrapper_kinds("x! as number satisfies number! as number satisfies number;"),
            ["satisfies", "as", "satisfies", "as", "!"]
        );
    }

    #[test]
    fn only_a_tagged_template_cannot_follow_an_optional_link() {
        let parses = |expression: &str| {
            let source = in_method(expression);
            let arena = Allocator::default();
            Parser::new(&arena, &source, SourceType::ts())
                .parse()
                .diagnostics
                .is_empty()
        };
        for wrap in 6..=15 {
            let (bare, ..) = wrapped((String::from("x?.p"), true, false), wrap);
            let (generated, ..) = wrapped((String::from("x?.p"), true, true), wrap);
            let illegal = matches!(wrap, 12 | 13);
            assert_eq!(parses(&bare), !illegal, "{bare}");
            assert_eq!(generated.starts_with("(x?.p)"), illegal, "{generated}");
            assert!(parses(&generated), "{generated}");
        }
    }

    proptest::proptest! {
        #[test]
        fn the_iterative_wrapper_walk_matches_the_recursive_one(
            run in wrapper_sources()
        ) {
            let source = in_method(&run);
            proptest::prop_assert_eq!(
                &traced(&source, false).events,
                &traced(&source, true).events,
                "{}",
                source
            );
        }
    }

    /// More than any machine can reserve, so its thread cannot start.
    const UNRESERVABLE: usize = usize::MAX >> 2;

    fn on_stacks(
        stacks: [usize; 2],
        mode: Mode,
    ) -> Result<FileAnalysis, InputError> {
        analyze_on(
            stacks,
            Path::new("good.ts"),
            b"const ok = () => 1",
            mode,
            false,
        )
        .map(|(file, _)| file)
    }

    #[test]
    fn a_thread_that_cannot_start_is_retried_on_the_smallest_stack() {
        let file = on_stacks([UNRESERVABLE, crate::nesting::MIN_STACK], Mode::Ordinary).unwrap();
        assert_eq!(file.status, FileStatus::Clean);
        assert!(file.warnings.is_empty(), "{:?}", file.warnings);
        let names: Vec<_> = file.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["ok"]);
    }

    #[test]
    fn a_thread_that_never_starts_skips_the_file_with_one_warning() {
        let file = on_stacks([UNRESERVABLE; 2], Mode::Ordinary).unwrap();
        assert_eq!(file.status, FileStatus::SkippedFatal);
        assert!(file.rows.is_empty());
        let [warning] = file.warnings.as_slice() else {
            panic!("{:?}", file.warnings)
        };
        assert!(
            warning.starts_with("good.ts: cannot start the analysis thread: "),
            "{warning}"
        );
    }

    #[test]
    fn a_comparison_needs_the_thread_to_start() {
        let error = on_stacks([UNRESERVABLE; 2], Mode::Strict(Side::Base)).unwrap_err();
        assert_eq!(error.side(), Some(Side::Base));
        assert_eq!(error.path(), Path::new("good.ts"));
        let message = error.to_string();
        assert!(
            message.starts_with("base good.ts: cannot start the analysis thread: "),
            "{message}"
        );
    }
}
