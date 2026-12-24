//! The nesting limit and the stack the analysis runs on.

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Expression, FunctionBody, JSXElement, JSXFragment, Program, Statement, TSImportTypeQualifier,
    TSQualifiedName, TSType,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use crate::analyze::{Slot, stack_wrapper, walk_type_suffixes};

pub(crate) const LIMIT: usize = 1_000;

pub(crate) const TOO_DEEP: &str = "nested deeper than 1,000 levels";

/// Room for `LIMIT` levels of the costliest nesting the parser and the
/// walks take, in a debug build, with headroom for larger frames elsewhere.
pub(crate) const MIN_STACK: usize = 64 << 20;

const MAX_STACK: usize = 1 << 30;

/// Each nesting level the parser recurses on costs at least one source
/// byte. In a debug build one byte of `[[[` costs the parser about 4.3 KiB,
/// the most measured, so a stack of this much per byte cannot overflow for
/// a source up to `MAX_STACK / STACK_PER_BYTE` bytes, 128 KiB. A larger
/// source gets `MAX_STACK` and can overflow when it is nested that deep. The
/// `MIN_STACK` retry covers a source up to 8 KiB the same way.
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

/// The stack to try first for a source of `source_len` bytes, then the one
/// to retry on when that cannot be reserved.
pub(crate) fn stacks(source_len: usize) -> [usize; 2] {
    [stack_size(source_len), MIN_STACK]
}

fn stack_size(source_len: usize) -> usize {
    source_len
        .saturating_mul(STACK_PER_BYTE)
        .clamp(MIN_STACK, MAX_STACK)
}

/// Runs `work` on a new thread with a `stack`-byte stack, so the analysis
/// depth does not depend on the caller's stack. A panic in `work` resumes on
/// the caller.
///
/// Files are analyzed on several threads at once. [`GATE`] retries a thread
/// that cannot start once with no other analysis thread alive, so a file a
/// serial run could analyze still gets its full stack. After the first such
/// failure the host is short of address space or commit, and the gate keeps
/// the live reservations within `STACK_BUDGET` from then on.
pub(crate) fn on_stack<T: Send>(
    stack: usize,
    work: impl FnOnce() -> T + Send,
) -> std::io::Result<T> {
    // A thread that fails to start drops the closure it was given, so the
    // work waits here for the attempt that starts.
    let work = Mutex::new(Some(work));
    let once = || {
        let work = work.lock().unwrap_or_else(PoisonError::into_inner).take();
        work.expect("only a started analysis thread takes the work")()
    };
    GATE.run(stack, |stack| start(stack, &once))
}

fn start<T: Send>(
    stack: usize,
    work: &(impl Fn() -> T + Sync),
) -> std::io::Result<T> {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("crapts-analysis".to_owned())
            .stack_size(stack)
            .spawn_scoped(scope, work)?;
        Ok(worker
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

/// Twice the largest single stack, so a serial run's reservation fits with
/// room to spare. It is not applied from the start because the largest
/// sources ask for the largest stacks and carry most of the work, so a
/// budget would serialize most of it on a host with room for all of them.
const STACK_BUDGET: usize = 2 * MAX_STACK;

static GATE: Gate = Gate::new();

/// Admits analysis threads in this process.
struct Gate {
    state: Mutex<Admitted>,
    changed: Condvar,
}

struct Admitted {
    live: usize,
    reserved: usize,
    isolating: bool,
    constrained: bool,
}

impl Gate {
    const fn new() -> Self {
        Self {
            state: Mutex::new(Admitted {
                live: 0,
                reserved: 0,
                isolating: false,
                constrained: false,
            }),
            changed: Condvar::new(),
        }
    }

    /// Runs `attempt` once admitted, and once more alone when it fails.
    fn run<T>(
        &self,
        stack: usize,
        attempt: impl Fn(usize) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let first = {
            let _pass = self.enter(stack, false);
            attempt(stack)
        };
        first.or_else(|_| {
            self.lock().constrained = true;
            let _pass = self.enter(stack, true);
            attempt(stack)
        })
    }

    /// Waits until no other thread is isolating and, once the host is
    /// constrained, until `stack` fits the budget beside the live ones or
    /// none is live. An `alone` pass also
    /// waits for every live thread to finish and holds new ones back until
    /// it drops.
    fn enter(
        &self,
        stack: usize,
        alone: bool,
    ) -> Pass<'_> {
        let mut state = self.lock();
        while state.isolating
            || (state.constrained
                && state.live > 0
                && state.reserved.saturating_add(stack) > STACK_BUDGET)
        {
            state = self.wait(state);
        }
        if alone {
            state.isolating = true;
            while state.live > 0 {
                state = self.wait(state);
            }
        }
        state.live += 1;
        state.reserved = state.reserved.saturating_add(stack);
        Pass {
            gate: self,
            stack,
            alone,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Admitted> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'g>(
        &self,
        state: MutexGuard<'g, Admitted>,
    ) -> MutexGuard<'g, Admitted> {
        // A gate that never opens fails a test instead of hanging the run.
        #[cfg(test)]
        {
            let (state, waited) = self
                .changed
                .wait_timeout(state, std::time::Duration::from_secs(60))
                .unwrap_or_else(PoisonError::into_inner);
            assert!(!waited.timed_out(), "the analysis gate stayed shut");
            state
        }
        #[cfg(not(test))]
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }
}

struct Pass<'g> {
    gate: &'g Gate,
    stack: usize,
    alone: bool,
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.lock();
        state.live -= 1;
        state.reserved = state.reserved.saturating_sub(self.stack);
        if self.alone {
            state.isolating = false;
        }
        self.gate.changed.notify_all();
    }
}

/// The chain nodes whose head shares their level. A parenthesis and a
/// prefix `<T>` assertion are not among them: each is a level of its own.
/// `#p in x` is among them, since `p in x` is a binary node.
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
            | AstKind::PrivateInExpression(_)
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

    /// A type node is a level when an expression sits below it, such as a
    /// computed key. A run of type suffixes adds none.
    fn visit_ts_type(
        &mut self,
        it: &TSType<'a>,
    ) {
        walk_type_suffixes(self, it);
    }

    /// Holds identifiers only, nested one node per `.B`.
    fn visit_ts_qualified_name(
        &mut self,
        _: &TSQualifiedName<'a>,
    ) {
    }

    /// Holds identifiers only, nested one node per `.B`.
    fn visit_ts_import_type_qualifier(
        &mut self,
        _: &TSImportTypeQualifier<'a>,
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
    use std::time::Duration;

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

    /// `levels` on a stack deep enough for 1,001 levels in a debug build.
    fn deep_levels(source: String) -> usize {
        on_stack(MIN_STACK, move || levels(&source)).unwrap()
    }

    fn nested(
        inner: &str,
        depth: usize,
    ) -> String {
        format!("{}{inner}{}", "(".repeat(depth), ")".repeat(depth))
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
        // Program, export, declaration, declarator and arrow. Oxc makes no
        // body node for an expression-bodied arrow.
        assert_eq!(levels("export const f = (x) => x"), 5);
        assert_eq!(levels("export const f = (x) => (((x)))"), 8);
    }

    #[test]
    fn the_scenario_source_reaches_the_limit_at_995_parentheses() {
        for (depth, deep) in [(990, false), (995, false), (996, true), (1_001, true)] {
            let source = format!("export const f = (x) => {}", nested("x", depth));
            let reached = on_stack(MIN_STACK, move || {
                let allocator = Allocator::default();
                let parsed = Parser::new(&allocator, &source, SourceType::ts()).parse();
                too_deep(&parsed.program)
            })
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
    fn each_reach_point_records_its_own_level() {
        assert_eq!(levels("{}"), 1);
        assert_eq!(levels("function f() {}"), 2);
        assert_eq!(levels("<a><a>t</a></a>;"), 3);
        assert_eq!(levels("<><>t</></>;"), 3);
    }

    #[test]
    fn nested_empty_blocks_pass_the_limit_at_1001() {
        let blocks = |depth: usize| format!("{}{}", "{".repeat(depth), "}".repeat(depth));
        assert_eq!(deep_levels(blocks(1_000)), LIMIT);
        assert_eq!(deep_levels(blocks(1_001)), LIMIT + 1);
    }

    #[test]
    fn nested_text_only_elements_pass_the_limit() {
        let elements = |depth: usize| format!("{}t{};", "<a>".repeat(depth), "</a>".repeat(depth));
        assert_eq!(deep_levels(elements(999)), LIMIT);
        assert_eq!(deep_levels(elements(1_001)), LIMIT + 1);
    }

    #[test]
    fn a_type_enclosing_no_expression_is_not_a_level() {
        assert_eq!(
            levels("type T = A<A<A<A<number>>>>;"),
            levels("type T = number;")
        );
        assert_eq!(levels("let v: A<A<A<number>>>;"), levels("let v: number;"));
        assert_eq!(levels("class C implements A.B<C> {}"), levels("class C {}"));
    }

    #[test]
    fn a_type_enclosing_an_expression_is_a_level() {
        // The interface and the type literal enclose a computed key as an
        // object literal does.
        assert_eq!(levels("interface I { [x]: T }"), 4);
        assert_eq!(levels("type T = { [x]: T };"), 4);
        assert_eq!(levels("const o = { [x]: 1 };"), 5);
        assert_eq!(levels("interface I { [((x))]: T }"), 6);
        assert_eq!(
            levels("type T = { [x]: T }[][]['k'];"),
            levels("type T = { [x]: T };")
        );
        assert_eq!(
            levels("let v: A<{ [x]: T }>;"),
            levels("let v: { [x]: T };") + 2
        );
        assert_eq!(added("x as { [((y))]: T };"), added("x as { [y]: T };") + 2);
        assert_eq!(added("<{ [((y))]: T }>x;"), added("<{ [y]: T }>x;") + 2);
        assert_eq!(added("x<{ [((y))]: T }>;"), added("x<{ [y]: T }>;") + 2);
    }

    #[test]
    fn a_computed_key_in_a_type_reaches_the_limit_at_997_parentheses() {
        for shape in [
            "interface Shape { [KEY]: string }",
            "type Shape = { [KEY]: string };",
        ] {
            let source = |depth| shape.replace("KEY", &nested("\"key\"", depth));
            assert_eq!(deep_levels(source(996)), LIMIT, "{shape}");
            assert_eq!(deep_levels(source(997)), LIMIT + 1, "{shape}");
        }
    }

    #[test]
    fn a_private_in_test_shares_its_chain_level() {
        for test in ["p in x && true", "#p in x && true"] {
            let method = |depth| {
                format!(
                    "class C {{ #p; m(x) {{ return {}; }} }}",
                    nested(test, depth)
                )
            };
            assert_eq!(levels(&method(0)), 8, "{test}");
            assert_eq!(deep_levels(method(992)), LIMIT, "{test}");
            assert_eq!(deep_levels(method(993)), LIMIT + 1, "{test}");
        }
    }

    #[test]
    fn the_walk_stops_one_level_past_the_limit() {
        let source = format!("{};", nested("x", 5_000));
        let reached = on_stack(256 << 20, move || levels(&source)).unwrap();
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
        assert_eq!(stacks(0), [MIN_STACK, MIN_STACK]);
        assert_eq!(stacks(usize::MAX), [MAX_STACK, MIN_STACK]);
    }

    #[test]
    fn the_warning_names_the_limit() {
        assert_eq!(LIMIT, 1_000);
        assert_eq!(TOO_DEEP, "nested deeper than 1,000 levels");
    }

    #[test]
    fn the_analysis_thread_is_named() {
        let name = on_stack(MIN_STACK, || {
            std::thread::current().name().map(str::to_owned)
        });
        assert_eq!(name.unwrap().as_deref(), Some("crapts-analysis"));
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

    const LARGE: usize = MIN_STACK + 1;

    /// Whether a thread entering `gate` with `stack` gets in while `held`
    /// is live, then once it is dropped.
    fn admitted_while(
        gate: &Gate,
        held: Pass<'_>,
        stack: usize,
        alone: bool,
    ) -> (bool, bool) {
        let (entered, admitted) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let _pass = gate.enter(stack, alone);
                entered.send(()).unwrap();
            });
            let during = admitted.recv_timeout(Duration::from_millis(100)).is_ok();
            drop(held);
            let after = during || admitted.recv_timeout(Duration::from_secs(5)).is_ok();
            (during, after)
        })
    }

    fn settled(gate: &Gate) -> (usize, usize, bool) {
        let state = gate.lock();
        (state.live, state.reserved, state.isolating)
    }

    fn constrained() -> Gate {
        let gate = Gate::new();
        gate.lock().constrained = true;
        gate
    }

    #[test]
    fn before_a_thread_fails_to_start_no_budget_holds_stacks_back() {
        let gate = Gate::new();
        let pass = gate.enter(usize::MAX, false);
        assert_eq!(admitted_while(&gate, pass, MAX_STACK, false), (true, true));
        assert_eq!(settled(&gate), (0, 0, false));
        assert!(!gate.lock().constrained);
    }

    #[test]
    fn a_constrained_host_shares_the_gate_up_to_the_budget() {
        let gate = constrained();
        for (held, stack, expected) in [
            (MIN_STACK, MIN_STACK, (true, true)),
            (MAX_STACK, MAX_STACK, (true, true)),
            (STACK_BUDGET - MIN_STACK, MIN_STACK, (true, true)),
            (STACK_BUDGET - MIN_STACK + 1, MIN_STACK, (false, true)),
            (STACK_BUDGET, 1, (false, true)),
            (usize::MAX, MIN_STACK, (false, true)),
        ] {
            let pass = gate.enter(held, false);
            assert_eq!(
                admitted_while(&gate, pass, stack, false),
                expected,
                "{held} {stack}"
            );
            assert_eq!(settled(&gate), (0, 0, false));
        }
        assert_eq!(STACK_BUDGET, 2 << 30);
    }

    #[test]
    fn a_stack_over_the_budget_runs_when_nothing_else_is_live() {
        let gate = constrained();
        let pass = gate.enter(STACK_BUDGET + 1, false);
        assert_eq!(settled(&gate), (1, STACK_BUDGET + 1, false));
        drop(pass);
        assert_eq!(settled(&gate), (0, 0, false));
    }

    #[test]
    fn an_isolated_thread_waits_for_the_live_ones_and_holds_back_new_ones() {
        let gate = Gate::new();
        let live = gate.enter(MIN_STACK, false);
        assert_eq!(admitted_while(&gate, live, MIN_STACK, true), (false, true));
        let alone = gate.enter(MIN_STACK, true);
        assert_eq!(
            admitted_while(&gate, alone, MIN_STACK, false),
            (false, true)
        );
        assert_eq!(settled(&gate), (0, 0, false));
    }

    #[test]
    fn a_thread_that_cannot_start_is_retried_once_with_nothing_else_live() {
        let gate = Gate::new();
        let events = Mutex::new(Vec::new());
        let (release, released) = std::sync::mpsc::channel();
        let released = Mutex::new(released);
        let (holding, held) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                gate.run(MIN_STACK, |_| {
                    holding.send(()).unwrap();
                    let released = released.lock().unwrap();
                    released.recv_timeout(Duration::from_secs(5)).unwrap();
                    std::thread::sleep(Duration::from_millis(50));
                    events.lock().unwrap().push("other done");
                    Ok(())
                })
            });
            held.recv_timeout(Duration::from_secs(5)).unwrap();
            let attempts = Mutex::new(Vec::new());
            let started = gate.run(LARGE, |stack| {
                attempts.lock().unwrap().push(stack);
                events.lock().unwrap().push("attempt");
                if attempts.lock().unwrap().len() == 1 {
                    release.send(()).unwrap();
                    return Err(std::io::Error::other("cannot start"));
                }
                Ok(settled(&gate))
            });
            assert_eq!(started.unwrap(), (1, LARGE, true));
            assert!(gate.lock().constrained);
            assert_eq!(attempts.into_inner().unwrap(), [LARGE, LARGE]);
        });
        assert_eq!(
            events.into_inner().unwrap(),
            ["attempt", "other done", "attempt"]
        );
        assert_eq!(settled(&gate), (0, 0, false));
    }

    #[test]
    fn a_thread_that_cannot_start_alone_either_is_an_error() {
        let gate = Gate::new();
        let attempts = Mutex::new(0);
        let started: std::io::Result<()> = gate.run(LARGE, |_| {
            *attempts.lock().unwrap() += 1;
            Err(std::io::Error::other("cannot start"))
        });
        assert_eq!(started.unwrap_err().to_string(), "cannot start");
        assert_eq!(*attempts.lock().unwrap(), 2);
        assert_eq!(settled(&gate), (0, 0, false));
    }

    #[test]
    fn a_panic_in_an_attempt_leaves_the_gate_open() {
        let gate = Gate::new();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            gate.run(LARGE, |_| -> std::io::Result<()> {
                panic!("in an attempt")
            })
        }));
        assert!(panicked.is_err());
        assert_eq!(settled(&gate), (0, 0, false));
        assert!(gate.run(LARGE, |_| Ok(())).is_ok());
    }

    #[test]
    #[should_panic(expected = "from the analysis thread")]
    fn a_panic_on_the_analysis_stack_reaches_the_caller() {
        let _ = on_stack(MIN_STACK, || panic!("from the analysis thread"));
    }
}
