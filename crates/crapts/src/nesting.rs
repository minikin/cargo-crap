//! The nesting limit and the stack the analysis runs on.

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Expression, FunctionBody, JSXElement, JSXFragment, Program, Statement, TSClassImplements,
    TSInterfaceDeclaration, TSType, TSTypeAliasDeclaration,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;

use crate::analyze::{Slot, stack_wrapper};

pub(crate) const LIMIT: usize = 1_000;

pub(crate) const TOO_DEEP: &str = "nested deeper than 1,000 levels";

/// Room for `LIMIT` levels of the costliest nesting the parser and the
/// walks take, in a debug build, with headroom for larger frames elsewhere.
const MIN_STACK: usize = 64 << 20;

const MAX_STACK: usize = 1 << 30;

/// Each nesting level the parser recurses on costs at least one source
/// byte. In a debug build one byte of `[[[` costs the parser about 4.3 KiB,
/// the most measured, so a stack of this much per byte cannot overflow
/// below `MAX_STACK`.
const STACK_PER_BYTE: usize = 8 << 10;

/// Whether any expression, statement, function body or JSX element in
/// `program` sits below more than `LIMIT` levels.
pub(crate) fn too_deep(program: &Program<'_>) -> bool {
    deepest(program) > LIMIT
}

/// The most levels above an expression, statement, function body or JSX
/// element, counted until one passes `LIMIT`.
fn deepest(program: &Program<'_>) -> usize {
    let mut levels = Levels::default();
    levels.visit_program(program);
    levels.deepest
}

pub(crate) fn stack_size(source_len: usize) -> usize {
    source_len
        .saturating_mul(STACK_PER_BYTE)
        .clamp(MIN_STACK, MAX_STACK)
}

/// Runs `work` on a new thread with a `stack`-byte stack, so the analysis
/// depth does not depend on the caller's stack. A panic in `work` resumes on
/// the caller.
pub(crate) fn on_stack<T: Send>(
    stack: usize,
    work: impl FnOnce() -> T + Send,
) -> std::io::Result<T> {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(scope, work)?;
        Ok(worker
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

/// The chain nodes whose head shares their level. A parenthesis and a
/// prefix `<T>` assertion are not among them: each is a level of its own.
fn is_chain(kind: AstKind<'_>) -> bool {
    matches!(
        kind,
        AstKind::StaticMemberExpression(_)
            | AstKind::ComputedMemberExpression(_)
            | AstKind::PrivateFieldExpression(_)
            | AstKind::CallExpression(_)
            | AstKind::TaggedTemplateExpression(_)
            | AstKind::ChainExpression(_)
            | AstKind::TSNonNullExpression(_)
            | AstKind::TSAsExpression(_)
            | AstKind::TSSatisfiesExpression(_)
            | AstKind::TSInstantiationExpression(_)
            | AstKind::BinaryExpression(_)
            | AstKind::LogicalExpression(_)
    )
}

/// A chain node's head is the only child that starts where the node does:
/// its object, callee, tag, wrapped expression or left operand.
fn shares_level(
    parent: AstKind<'_>,
    child: AstKind<'_>,
) -> bool {
    is_chain(parent) && is_chain(child) && parent.span().start == child.span().start
}

/// Walks chains on a work stack, since a chain takes one level however long
/// it is, and stops descending one level past `LIMIT`.
#[derive(Default)]
struct Levels<'a> {
    /// Each entered node, with whether it took a level of its own.
    open: Vec<(AstKind<'a>, bool)>,
    depth: usize,
    deepest: usize,
}

impl<'a> Levels<'a> {
    /// Records the depth at a node that a level can enclose, and whether
    /// to walk below it.
    fn reach(&mut self) -> bool {
        self.deepest = self.deepest.max(self.depth);
        self.deepest <= LIMIT
    }

    /// Walks `root` and the chain below it in the order of their `walk_*`,
    /// entering every chain node, binary and logical ones included, which
    /// the scoring walk's chain stack does not enter.
    fn walk_chain<'b>(
        &mut self,
        root: &'b Expression<'a>,
    ) {
        let mut work = vec![Step::Enter(root)];
        while let Some(step) = work.pop() {
            match step {
                Step::Enter(expr) => {
                    if !self.reach() {
                        continue;
                    }
                    let Some(part) = chain_part(self, expr) else {
                        walk::walk_expression(self, expr);
                        continue;
                    };
                    self.enter_node(part.kind);
                    if let Slot::Lead(annotation) = part.slot {
                        self.visit_ts_type(annotation);
                    }
                    work.push(Step::Leave(part.kind, part.slot));
                    if let Some(right) = part.right {
                        work.push(Step::Enter(right));
                    }
                    work.push(Step::Enter(part.inner));
                },
                Step::Leave(kind, slot) => {
                    slot.visit_after(self);
                    self.leave_node(kind);
                },
            }
        }
    }
}

enum Step<'a, 'b> {
    Enter(&'b Expression<'a>),
    Leave(AstKind<'a>, Slot<'a, 'b>),
}

/// A chain node split for the work stack: its head, the right operand of a
/// binary or logical node, and the other parts its `walk_*` visits.
struct ChainPart<'a, 'b> {
    kind: AstKind<'a>,
    inner: &'b Expression<'a>,
    right: Option<&'b Expression<'a>>,
    slot: Slot<'a, 'b>,
}

fn chain_part<'a, 'b, V: Visit<'a>>(
    visitor: &V,
    expr: &'b Expression<'a>,
) -> Option<ChainPart<'a, 'b>> {
    let operands = |kind, left, right| ChainPart {
        kind,
        inner: left,
        right: Some(right),
        slot: Slot::None,
    };
    match expr {
        Expression::BinaryExpression(node) => Some(operands(
            AstKind::BinaryExpression(visitor.alloc(node)),
            &node.left,
            &node.right,
        )),
        Expression::LogicalExpression(node) => Some(operands(
            AstKind::LogicalExpression(visitor.alloc(node)),
            &node.left,
            &node.right,
        )),
        _ => stack_wrapper(visitor, expr).map(|wrapper| ChainPart {
            kind: wrapper.kind,
            inner: wrapper.inner,
            right: None,
            slot: wrapper.slot,
        }),
    }
}

impl<'a> Visit<'a> for Levels<'a> {
    fn enter_node(
        &mut self,
        kind: AstKind<'a>,
    ) {
        let own = !self
            .open
            .last()
            .is_some_and(|&(parent, _)| shares_level(parent, kind));
        self.depth += usize::from(own);
        self.open.push((kind, own));
    }

    fn leave_node(
        &mut self,
        _kind: AstKind<'a>,
    ) {
        if let Some((_, own)) = self.open.pop() {
            self.depth -= usize::from(own);
        }
    }

    fn visit_expression(
        &mut self,
        it: &Expression<'a>,
    ) {
        if !self.reach() {
            return;
        }
        if chain_part(self, it).is_some() {
            self.walk_chain(it);
        } else {
            walk::walk_expression(self, it);
        }
    }

    fn visit_statement(
        &mut self,
        it: &Statement<'a>,
    ) {
        if self.reach() {
            walk::walk_statement(self, it);
        }
    }

    fn visit_function_body(
        &mut self,
        it: &FunctionBody<'a>,
    ) {
        if self.reach() {
            walk::walk_function_body(self, it);
        }
    }

    fn visit_jsx_element(
        &mut self,
        it: &JSXElement<'a>,
    ) {
        if self.reach() {
            walk::walk_jsx_element(self, it);
        }
    }

    /// Types are skipped as the scoring walk skips them. An expression inside
    /// one, such as a computed key, does not run.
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
        _: &TSTypeAliasDeclaration<'a>,
    ) {
    }

    fn visit_ts_class_implements(
        &mut self,
        _: &TSClassImplements<'a>,
    ) {
    }

    fn visit_jsx_fragment(
        &mut self,
        it: &JSXFragment<'a>,
    ) {
        if self.reach() {
            walk::walk_jsx_fragment(self, it);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc_allocator::Allocator;
    use oxc_parser::Parser;
    use oxc_span::SourceType;

    fn levels(source: &str) -> usize {
        let allocator = Allocator::default();
        let grammar = if source.contains("</") {
            SourceType::tsx()
        } else {
            SourceType::ts()
        };
        let parsed = Parser::new(&allocator, source, grammar).parse();
        assert!(
            parsed.diagnostics.is_empty(),
            "{source}: {:?}",
            parsed.diagnostics
        );
        deepest(&parsed.program)
    }

    /// Levels below which `x` sits in `source`, past those of a bare `x;`.
    fn added(source: &str) -> usize {
        levels(source) - levels("x;")
    }

    #[test]
    fn every_enclosing_node_from_the_top_of_the_file_is_a_level() {
        // Program, statement and expression: `x` itself encloses nothing.
        assert_eq!(levels("x;"), 2);
        assert_eq!(levels(""), 0);
        // Program, declaration, declarator, arrow and body.
        assert_eq!(levels("export const f = (x) => x"), 5);
        assert_eq!(levels("export const f = (x) => (((x)))"), 8);
    }

    #[test]
    fn the_scenario_source_reaches_the_limit_at_995_parentheses() {
        let source = |depth: usize| {
            format!(
                "export const f = (x) => {}x{}",
                "(".repeat(depth),
                ")".repeat(depth)
            )
        };
        for (depth, deep) in [(990, false), (995, false), (996, true), (1_001, true)] {
            let source = source(depth);
            let reached = std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn(move || {
                    let allocator = Allocator::default();
                    let parsed = Parser::new(&allocator, &source, SourceType::ts()).parse();
                    too_deep(&parsed.program)
                })
                .unwrap()
                .join()
                .unwrap();
            assert_eq!(reached, deep, "{depth}");
        }
    }

    #[test]
    fn each_nesting_node_adds_one_level() {
        for (source, extra) in [
            ("(x);", 1),
            ("((x));", 2),
            ("!x;", 1),
            ("!!x;", 2),
            ("[x];", 1),
            ("[[x]];", 2),
            ("<T>x;", 1),
            ("<T><T>x;", 2),
            ("x ? x : x;", 1),
            ("x ? x : x ? x : x;", 2),
            ("y = x;", 1),
            ("y = y = x;", 2),
            ("y ** x;", 1),
            ("y ** y ** x;", 2),
            ("y + (y + x);", 3),
            ("f(x);", 1),
            ("f(f(x));", 2),
            ("y[x];", 1),
            ("y[y[x]];", 2),
        ] {
            assert_eq!(added(source), extra, "{source}");
        }
    }

    #[test]
    fn one_left_nested_chain_shares_a_level() {
        for (source, extra) in [
            ("x.a;", 1),
            ("x.a.b.c.d;", 1),
            ("x.a().b[0]`t`?.c!;", 1),
            ("x!;", 1),
            ("x!!!;", 1),
            ("x as T as U satisfies V;", 1),
            ("x<<T>() => T><<T>() => T>;", 1),
            ("x!.a! as T;", 1),
            ("x + y;", 1),
            ("x + y + y + y;", 1),
            ("x || y && y;", 2),
            ("x && y || y;", 1),
            ("x && y && y && y;", 1),
            ("x.a + y;", 1),
            ("x! + y as T + y;", 1),
        ] {
            assert_eq!(added(source), extra, "{source}");
        }
    }

    #[test]
    fn statements_bodies_and_elements_are_levels() {
        let base = levels("x;");
        assert_eq!(levels("if (x) x;") - base, 1);
        assert_eq!(levels("if (x) if (x) x;") - base, 2);
        assert_eq!(levels("if (x) {} else if (x) {} else if (x) x;") - base, 3);
        assert_eq!(levels("{ x; }") - base, 1);
        assert_eq!(levels("{ { x; } }") - base, 2);
        assert_eq!(levels("function f() { x; }") - base, 2);
        assert_eq!(levels("<a>{x}</a>;"), levels("<a></a>;") + 2);
        assert_eq!(levels("<a><a>{x}</a></a>;"), levels("<a>{x}</a>;") + 1);
        assert_eq!(levels("<><>{x}</></>;"), levels("<>{x}</>;") + 1);
        assert_eq!(levels("<>{x}</>;"), levels("<></>;") + 2);
    }

    #[test]
    fn a_type_is_not_a_level() {
        assert_eq!(
            levels("type T = A<A<A<A<number>>>>;"),
            levels("type T = number;")
        );
        assert_eq!(levels("let v: A<A<A<number>>>;"), levels("let v: number;"));
        assert_eq!(levels("let v: { [((x))]: T };"), levels("let v: T;"));
        assert_eq!(
            levels("interface I { [((x))]: T }"),
            levels("interface I {}")
        );
        assert_eq!(levels("class C implements A.B {}"), levels("class C {}"));
        assert_eq!(added("x as { [((y))]: T };"), 1);
        assert_eq!(added("<{ [((y))]: T }>x;"), 1);
        assert_eq!(added("x<{ [((y))]: T }>;"), 1);
    }

    #[test]
    fn the_walk_stops_one_level_past_the_limit() {
        let source = format!("{}x{};", "(".repeat(5_000), ")".repeat(5_000));
        let reached = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(move || levels(&source))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(reached, LIMIT + 1);
    }

    #[test]
    fn the_stack_grows_with_the_source_between_a_floor_and_a_cap() {
        assert_eq!(stack_size(0), MIN_STACK);
        assert_eq!(stack_size(MIN_STACK / STACK_PER_BYTE), MIN_STACK);
        assert_eq!(
            stack_size(MIN_STACK / STACK_PER_BYTE + 1),
            MIN_STACK + STACK_PER_BYTE
        );
        assert_eq!(stack_size(MAX_STACK / STACK_PER_BYTE), MAX_STACK);
        assert_eq!(stack_size(MAX_STACK / STACK_PER_BYTE + 1), MAX_STACK);
        assert_eq!(stack_size(usize::MAX), MAX_STACK);
        assert_eq!(MIN_STACK, 64 << 20);
        assert_eq!(MAX_STACK, 1 << 30);
        assert_eq!(STACK_PER_BYTE, 8 << 10);
    }

    /// At least 1 KiB of stack per call, so 8,192 calls overflow a test
    /// thread's 2 MiB.
    fn recurse(depth: usize) -> usize {
        let frame = std::hint::black_box([1u8; 1 << 10]);
        if depth == 0 {
            0
        } else {
            recurse(depth - 1) + usize::from(frame[depth % frame.len()])
        }
    }

    #[test]
    fn work_runs_on_a_stack_of_the_requested_size() {
        assert_eq!(on_stack(64 << 20, || recurse(8_192)).unwrap(), 8_192);
    }

    #[test]
    fn a_stack_that_cannot_be_reserved_is_an_error() {
        assert!(on_stack(usize::MAX >> 2, || ()).is_err());
    }

    #[test]
    #[should_panic(expected = "from the analysis thread")]
    fn a_panic_on_the_analysis_stack_reaches_the_caller() {
        let _ = on_stack(MIN_STACK, || panic!("from the analysis thread"));
    }
}
