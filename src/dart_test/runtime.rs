//! Validate and bind all code before running a suite, including functions it never calls.

use super::Program;
use super::syntax::{Expr, Expression, Function, Op, Statement, Stmt, Type, Value, diagnostic};
use anyhow::{Result, bail};
use std::cell::RefCell;
use std::collections::{HashMap, hash_map::Entry};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FnId(usize, usize);

type Namespace<'a> = HashMap<&'a str, FnId>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Function(FnId),
    Test,
    Group,
    SetUp,
    Expect,
    Equals,
    BoolMatcher(bool),
}

struct Instruction {
    line: usize,
    op: Code,
}

enum Code {
    Push(Value),
    Load(usize),
    Store,
    DeclareLate,
    Assign(usize),
    Discard,
    Return,
    Negate,
    Not,
    Binary(Op),
    Call(FnId, usize),
    Register(Vec<Instruction>),
    Group(Vec<Instruction>),
    SetUp(Vec<Instruction>),
    Expect,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Registration,
    Test,
    Function,
}

impl Program {
    fn function(&self, id: FnId) -> &Function {
        &self.modules[id.0].source.functions[id.1]
    }

    fn public_names(&self) -> Result<Vec<Namespace<'_>>> {
        let mut public = vec![HashMap::new(); self.modules.len()];
        let mut exporters = vec![Vec::new(); self.modules.len()];
        let mut pending = Vec::new();
        for (id, module) in self.modules.iter().enumerate() {
            for (index, function) in module.source.functions.iter().enumerate() {
                let name = function.name.as_str();
                let function_id = FnId(id, index);
                if public[id].insert(name, function_id).is_some() {
                    return Err(diagnostic(
                        &module.path,
                        function.line,
                        format_args!("duplicate function `{name}`"),
                    ));
                }
                if !name.starts_with('_') {
                    pending.push((id, name, function_id));
                }
            }
            public[id].retain(|name, _| !name.starts_with('_'));
            for &(line, target) in &module.exports {
                exporters[target].push((id, line));
            }
        }

        // Seed every local name before propagating exports, including through cycles.
        while let Some((target, name, function)) = pending.pop() {
            for &(id, line) in &exporters[target] {
                match public[id].entry(name) {
                    Entry::Vacant(entry) => {
                        entry.insert(function);
                        pending.push((id, name, function));
                    }
                    Entry::Occupied(entry) if entry.get().0 != id && *entry.get() != function => {
                        return Err(diagnostic(
                            &self.modules[id].path,
                            line,
                            format_args!("ambiguous export `{name}`"),
                        ));
                    }
                    Entry::Occupied(_) => (),
                }
            }
        }
        Ok(public)
    }

    pub(super) fn run(&self) -> Result<bool> {
        let entry = &self.modules[0];
        let main = entry
            .source
            .functions
            .iter()
            .position(|f| f.name == "main")
            .ok_or_else(|| diagnostic(&entry.path, 1, "expected `void main()` in test suite"))?;
        let main = FnId(0, main);
        let function = self.function(main);
        if function.result != Type::Void || !function.params.is_empty() {
            return Err(diagnostic(
                &entry.path,
                function.line,
                "expected `void main()` in test suite",
            ));
        }

        let public = self.public_names()?;
        let mut code = Vec::new();
        for (id, module) in self.modules.iter().enumerate() {
            let mut functions = Vec::new();
            for (index, function) in module.source.functions.iter().enumerate() {
                let compiler = Compiler {
                    program: self,
                    public: &public,
                    module: id,
                    scope: if FnId(id, index) == main {
                        Scope::Registration
                    } else {
                        Scope::Function
                    },
                };
                functions.push(compiler.function(function)?);
            }
            code.push(functions);
        }

        let mut vm = Vm {
            program: self,
            code: &code,
            tests: Vec::new(),
            groups: vec![Group::default()],
            group: 0,
            steps: STEP_LIMIT,
            registering: true,
        };
        vm.execute(0, &code[0][main.1], Vec::new(), 0)?;
        vm.registering = false;
        let tests = std::mem::take(&mut vm.tests);
        if tests.is_empty() {
            return Err(diagnostic(
                &entry.path,
                function.line,
                "no tests registered",
            ));
        }
        let mut passed = true;
        for test in tests {
            vm.steps = STEP_LIMIT;
            let name = test.name.escape_debug();
            match vm.run_test(test.group, test.body) {
                Ok(_) => println!("[PASS] {name} ({})", entry.path.display()),
                Err(error) => {
                    println!("[FAIL] {name} ({})", entry.path.display());
                    eprintln!("{error:#}");
                    passed = false;
                }
            }
        }
        Ok(passed)
    }
}

#[derive(Clone, Copy)]
struct Local {
    ty: Type,
    slot: usize,
    mutable: bool,
}

type Locals<'a> = HashMap<&'a str, Local>;

struct Compiler<'a> {
    program: &'a Program,
    public: &'a [Namespace<'a>],
    module: usize,
    scope: Scope,
}

impl Compiler<'_> {
    fn error(&self, line: usize, message: impl std::fmt::Display) -> anyhow::Error {
        diagnostic(&self.program.modules[self.module].path, line, message)
    }

    fn lookup(&self, name: &str, line: usize) -> Result<Option<Target>> {
        let module = &self.program.modules[self.module];
        let mut target = module
            .source
            .functions
            .iter()
            .position(|f| f.name == name)
            .map(|index| Target::Function(FnId(self.module, index)));
        if target.is_some() || name.starts_with('_') {
            return Ok(target);
        }
        if module.test_api {
            target = match name {
                "test" => Some(Target::Test),
                "group" => Some(Target::Group),
                "setUp" => Some(Target::SetUp),
                "expect" => Some(Target::Expect),
                "equals" => Some(Target::Equals),
                "isTrue" => Some(Target::BoolMatcher(true)),
                "isFalse" => Some(Target::BoolMatcher(false)),
                _ => None,
            };
        }
        for &import in &module.imports {
            if let Some(&id) = self.public[import].get(name) {
                let imported = Target::Function(id);
                if target.is_some() && target != Some(imported) {
                    return Err(self.error(line, format_args!("ambiguous imported name `{name}`")));
                }
                target = Some(imported);
            }
        }
        Ok(target)
    }

    fn target(&self, name: &str, line: usize, locals: &Locals<'_>) -> Result<Target> {
        if locals.contains_key(name) {
            return Err(self.error(line, format_args!("local `{name}` is not a function")));
        }
        self.lookup(name, line)?.ok_or_else(|| {
            self.error(
                line,
                format_args!("unknown or unsupported function `{name}`"),
            )
        })
    }

    fn function(&self, function: &Function) -> Result<Vec<Instruction>> {
        let mut locals = Locals::new();
        for (slot, (ty, name)) in function.params.iter().enumerate() {
            let local = Local {
                ty: *ty,
                slot,
                mutable: true,
            };
            if locals.insert(name, local).is_some() {
                return Err(self.error(function.line, format_args!("duplicate parameter `{name}`")));
            }
        }
        self.body(&function.body, locals, function.result, function.line)
    }

    fn body<'a>(
        &self,
        body: &'a [Stmt],
        mut locals: Locals<'a>,
        result: Type,
        line: usize,
    ) -> Result<Vec<Instruction>> {
        let mut instructions = Vec::new();
        let mut returned = false;
        for stmt in body {
            let at = stmt.line;
            if returned {
                return Err(self.error(at, "statements after a return are unsupported"));
            }
            let op = match &stmt.kind {
                Statement::Local {
                    declared,
                    name,
                    initializer,
                    mutable,
                } => {
                    if locals.contains_key(name.as_str())
                        || self
                            .lookup(name, at)?
                            .is_some_and(|target| !matches!(target, Target::BoolMatcher(_)))
                    {
                        return Err(self.error(
                            at,
                            format_args!("duplicate or shadowing local `{name}` is unsupported"),
                        ));
                    }
                    let (ty, op) = if let Some(expr) = initializer {
                        let ty = self.expr(expr, &locals, &mut instructions)?;
                        self.scalar(expr.line, ty)?;
                        self.require(expr.line, declared.unwrap_or(ty), ty)?;
                        (ty, Code::Store)
                    } else {
                        (
                            declared.expect("late local with an explicit type"),
                            Code::DeclareLate,
                        )
                    };
                    locals.insert(
                        name,
                        Local {
                            ty,
                            slot: locals.len(),
                            mutable: *mutable,
                        },
                    );
                    op
                }
                Statement::Assign(name, value) => {
                    let local = self.local(name, at, &locals)?;
                    if !local.mutable {
                        return Err(
                            self.error(at, format_args!("cannot assign to final local `{name}`"))
                        );
                    }
                    let ty = self.expr(value, &locals, &mut instructions)?;
                    self.require(value.line, local.ty, ty)?;
                    Code::Assign(local.slot)
                }
                Statement::Return(value) => {
                    if let Some(value) = value {
                        let ty = self.expr(value, &locals, &mut instructions)?;
                        self.scalar(value.line, ty)?;
                        self.require(at, result, ty)?;
                    } else {
                        self.require(at, result, Type::Void)?;
                        instructions.push(Instruction {
                            line: at,
                            op: Code::Push(Value::Void),
                        });
                    }
                    returned = true;
                    Code::Return
                }
                Statement::Eval(expr) => {
                    self.expr(expr, &locals, &mut instructions)?;
                    Code::Discard
                }
            };
            instructions.push(Instruction { line: at, op });
        }
        if !returned && result != Type::Void {
            return Err(self.error(
                line,
                format_args!("missing return value of type `{result}`"),
            ));
        }
        Ok(instructions)
    }

    fn scalar(&self, line: usize, ty: Type) -> Result<()> {
        if ty == Type::Void {
            return Err(self.error(line, "expected a scalar value, got `void`"));
        }
        Ok(())
    }

    fn require(&self, line: usize, expected: Type, actual: Type) -> Result<()> {
        if expected != actual {
            return Err(self.error(line, format_args!("expected `{expected}`, got `{actual}`")));
        }
        Ok(())
    }

    fn local(&self, name: &str, line: usize, locals: &Locals<'_>) -> Result<Local> {
        locals
            .get(name)
            .copied()
            .ok_or_else(|| self.error(line, format_args!("unknown or unsupported value `{name}`")))
    }

    fn callback(&self, expr: &Expr, locals: &Locals<'_>, scope: Scope) -> Result<Vec<Instruction>> {
        let Expression::Callback(body) = &expr.kind else {
            return Err(self.error(expr.line, "expected a synchronous callback `() { ... }`"));
        };
        Compiler { scope, ..*self }.body(body, locals.clone(), Type::Void, expr.line)
    }

    fn expr(&self, expr: &Expr, locals: &Locals<'_>, out: &mut Vec<Instruction>) -> Result<Type> {
        let line = expr.line;
        let (op, ty) = match &expr.kind {
            Expression::Literal(value) => (Code::Push(value.clone()), value.ty()),
            Expression::Local(name) => {
                let local = self.local(name, line, locals)?;
                (Code::Load(local.slot), local.ty)
            }
            Expression::Callback(_) => {
                return Err(self.error(
                    line,
                    "callbacks are supported only in supported test API calls",
                ));
            }
            Expression::Negate(value) => {
                let ty = self.expr(value, locals, out)?;
                self.require(line, Type::Int, ty)?;
                (Code::Negate, Type::Int)
            }
            Expression::Not(value) => {
                let ty = self.expr(value, locals, out)?;
                self.require(line, Type::Bool, ty)?;
                (Code::Not, Type::Bool)
            }
            Expression::Binary(op, lhs, rhs) => {
                let left = self.expr(lhs, locals, out)?;
                let right = self.expr(rhs, locals, out)?;
                let ty = match op {
                    Op::Eq | Op::Ne => {
                        self.scalar(lhs.line, left)?;
                        self.scalar(rhs.line, right)?;
                        Type::Bool
                    }
                    _ => {
                        self.require(lhs.line, Type::Int, left)?;
                        self.require(rhs.line, Type::Int, right)?;
                        Type::Int
                    }
                };
                (Code::Binary(*op), ty)
            }
            Expression::Call(name, args) => self.call(name, args, line, locals, out)?,
        };
        out.push(Instruction { line, op });
        Ok(ty)
    }

    fn call(
        &self,
        name: &str,
        args: &[Expr],
        line: usize,
        locals: &Locals<'_>,
        out: &mut Vec<Instruction>,
    ) -> Result<(Code, Type)> {
        let target = self.target(name, line, locals)?;
        let op = match target {
            Target::Function(id) => {
                let function = self.program.function(id);
                if args.len() != function.params.len() {
                    return Err(self.error(
                        line,
                        format_args!(
                            "`{name}` takes {} positional arguments, got {}",
                            function.params.len(),
                            args.len()
                        ),
                    ));
                }
                for (actual, (expected, _)) in args.iter().zip(&function.params) {
                    let ty = self.expr(actual, locals, out)?;
                    self.require(actual.line, *expected, ty)?;
                }
                return Ok((Code::Call(id, args.len()), function.result));
            }
            Target::Test | Target::Group | Target::SetUp if self.scope != Scope::Registration => {
                return Err(self.error(
                    line,
                    format_args!("`{name}` is only supported while registering tests"),
                ));
            }
            Target::Test | Target::Group => {
                let [description, callback] = args else {
                    return Err(
                        self.error(line, format_args!("expected `{name}(name, () {{ ... }})`"))
                    );
                };
                let ty = self.expr(description, locals, out)?;
                self.require(description.line, Type::String, ty)?;
                if target == Target::Group {
                    Code::Group(self.callback(callback, locals, Scope::Registration)?)
                } else {
                    Code::Register(self.callback(callback, locals, Scope::Test)?)
                }
            }
            Target::SetUp => {
                let [callback] = args else {
                    return Err(self.error(line, "expected `setUp(() { ... })`"));
                };
                Code::SetUp(self.callback(callback, locals, Scope::Test)?)
            }
            Target::Expect => {
                if self.scope == Scope::Registration {
                    return Err(self.error(
                        line,
                        "`expect` is only supported inside test or setup callbacks",
                    ));
                }
                let [actual, expected] = args else {
                    return Err(self.error(line, "expected `expect(actual, expected)`"));
                };
                let ty = self.expr(actual, locals, out)?;
                self.scalar(actual.line, ty)?;
                self.matcher(expected, locals, out)?;
                Code::Expect
            }
            Target::BoolMatcher(_) => {
                return Err(self.error(line, format_args!("`{name}` is a matcher, not a function")));
            }
            Target::Equals => {
                return Err(self.error(
                    line,
                    "`equals` is only supported as the second argument to `expect`",
                ));
            }
        };
        Ok((op, Type::Void))
    }

    fn matcher(
        &self,
        expected: &Expr,
        locals: &Locals<'_>,
        out: &mut Vec<Instruction>,
    ) -> Result<()> {
        let line = expected.line;
        if let Expression::Local(name) = &expected.kind
            && !locals.contains_key(name.as_str())
            && let Some(Target::BoolMatcher(value)) = self.lookup(name, line)?
        {
            out.push(Instruction {
                line,
                op: Code::Push(Value::Bool(value)),
            });
            return Ok(());
        }
        let value = if let Expression::Call(name, args) = &expected.kind
            && self.target(name, line, locals)? == Target::Equals
        {
            let [value] = args.as_slice() else {
                return Err(self.error(line, "expected `equals(value)`"));
            };
            value
        } else {
            expected
        };
        let ty = self.expr(value, locals, out)?;
        self.scalar(value.line, ty)
    }
}

const STEP_LIMIT: usize = 1_000_000;
const CALL_DEPTH_LIMIT: usize = 64;

// Each callback gets its own frame but captures the enclosing bindings, not their values.
type Slot = Rc<RefCell<Option<Value>>>;

#[derive(Clone)]
struct Callback<'a> {
    code: &'a [Instruction],
    locals: Vec<Slot>,
}

struct Test<'a> {
    name: String,
    group: usize,
    body: Callback<'a>,
}

#[derive(Default)]
struct Group<'a> {
    parent: Option<usize>,
    name: String,
    setups: Vec<Callback<'a>>,
}

struct Vm<'a> {
    program: &'a Program,
    code: &'a [Vec<Vec<Instruction>>],
    tests: Vec<Test<'a>>,
    groups: Vec<Group<'a>>,
    group: usize,
    steps: usize,
    registering: bool,
}

impl<'a> Vm<'a> {
    fn run_test(&mut self, group: usize, body: Callback<'a>) -> Result<Value> {
        let mut groups = Vec::new();
        let mut next = Some(group);
        while let Some(id) = next {
            groups.push(id);
            next = self.groups[id].parent;
        }
        for group in groups.into_iter().rev() {
            for index in 0..self.groups[group].setups.len() {
                let setup = self.groups[group].setups[index].clone();
                self.execute(0, setup.code, setup.locals, 0)?;
            }
        }
        self.execute(0, body.code, body.locals, 0)
    }

    fn execute(
        &mut self,
        module: usize,
        code: &'a [Instruction],
        mut locals: Vec<Slot>,
        depth: usize,
    ) -> Result<Value> {
        let path = &self.program.modules[module].path;
        if depth >= CALL_DEPTH_LIMIT {
            let line = code.first().map_or(1, |instruction| instruction.line);
            return Err(diagnostic(path, line, "Dart call depth limit exceeded"));
        }
        let mut stack = Vec::new();
        for Instruction { line, op } in code {
            let error = |msg| diagnostic(path, *line, msg);
            self.steps = self
                .steps
                .checked_sub(1)
                .ok_or_else(|| error("execution step limit exceeded"))?;
            // The compiler supplies each instruction's stack operands and types.
            let top = |stack: &mut Vec<Value>| stack.pop().expect("compiled stack operand");
            let integer = |value| match value {
                Value::Int(n) => n,
                _ => unreachable!("compiled integer operand"),
            };
            match op {
                Code::Push(value) => stack.push(value.clone()),
                Code::Load(slot) => stack.push(
                    locals[*slot]
                        .borrow()
                        .clone()
                        .ok_or_else(|| error("late local read before initialization"))?,
                ),
                Code::Store => locals.push(Rc::new(RefCell::new(Some(top(&mut stack))))),
                Code::DeclareLate => locals.push(Rc::new(RefCell::new(None))),
                Code::Assign(slot) => *locals[*slot].borrow_mut() = Some(top(&mut stack)),
                Code::Discard => {
                    top(&mut stack);
                }
                Code::Return => return Ok(top(&mut stack)),
                Code::Negate => {
                    let n = integer(top(&mut stack));
                    stack.push(Value::Int(
                        n.checked_neg().ok_or_else(|| error("integer overflow"))?,
                    ));
                }
                Code::Not => {
                    let Value::Bool(value) = top(&mut stack) else {
                        unreachable!("compiled boolean operand");
                    };
                    stack.push(Value::Bool(!value));
                }
                Code::Binary(op) => {
                    let right = top(&mut stack);
                    let left = top(&mut stack);
                    let value = match op {
                        Op::Eq => Value::Bool(left == right),
                        Op::Ne => Value::Bool(left != right),
                        _ => {
                            let (left, right) = (integer(left), integer(right));
                            let n = match op {
                                Op::Add => left.checked_add(right),
                                Op::Sub => left.checked_sub(right),
                                Op::Mul => left.checked_mul(right),
                                Op::Modulo => Some(match right {
                                    0 => return Err(error("modulo by zero")),
                                    -1 => 0, // i64::MIN % -1 would overflow in Rust.
                                    _ => left.rem_euclid(right),
                                }),
                                _ => unreachable!(),
                            };
                            Value::Int(n.ok_or_else(|| error("integer overflow"))?)
                        }
                    };
                    stack.push(value);
                }
                Code::Call(FnId(module, index), argc) => {
                    let args = stack
                        .split_off(stack.len() - argc)
                        .into_iter()
                        .map(|arg| Rc::new(RefCell::new(Some(arg))))
                        .collect();
                    let value =
                        self.execute(*module, &self.code[*module][*index], args, depth + 1)?;
                    stack.push(value);
                }
                Code::Register(_) | Code::Group(_) | Code::SetUp(_) if !self.registering => {
                    return Err(error("registration is closed after tests start running"));
                }
                Code::Register(code) | Code::Group(code) => {
                    let Value::String(name) = top(&mut stack) else {
                        unreachable!("compiled test/group description");
                    };
                    let group = &self.groups[self.group];
                    let name = if group.parent.is_some() {
                        format!("{} {name}", group.name)
                    } else {
                        name
                    };
                    if matches!(op, Code::Group(_)) {
                        let parent = self.group;
                        self.group = self.groups.len();
                        self.groups.push(Group {
                            parent: Some(parent),
                            name,
                            setups: Vec::new(),
                        });
                        self.execute(module, code, locals.clone(), depth + 1)?;
                        self.group = parent;
                    } else {
                        self.tests.push(Test {
                            name,
                            group: self.group,
                            body: Callback {
                                code,
                                locals: locals.clone(),
                            },
                        });
                    }
                    stack.push(Value::Void);
                }
                Code::SetUp(code) => {
                    self.groups[self.group].setups.push(Callback {
                        code,
                        locals: locals.clone(),
                    });
                    stack.push(Value::Void);
                }
                Code::Expect => {
                    if self.registering {
                        return Err(error(
                            "`expect` is only supported inside test or setup callbacks",
                        ));
                    }
                    let expected = top(&mut stack);
                    let actual = top(&mut stack);
                    if actual != expected {
                        bail!(diagnostic(
                            path,
                            *line,
                            format_args!("expected {expected}, got {actual}")
                        ));
                    }
                    stack.push(Value::Void);
                }
            }
        }
        Ok(Value::Void)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dart_test::{Module, syntax};
    use std::path::PathBuf;

    fn run_main(body: &str) -> Result<bool> {
        run_source(&format!("void main() {{\n{body}\n}}"))
    }

    fn run_source(text: &str) -> Result<bool> {
        let path = PathBuf::from("suite.dart");
        let source = Rc::new(syntax::parse(&path, text)?);
        Program {
            modules: vec![Module {
                path,
                source,
                imports: Vec::new(),
                exports: Vec::new(),
                test_api: true,
            }],
        }
        .run()
    }

    #[test]
    fn assertion_helpers_use_the_active_test_or_setup_context() {
        let run = |body| {
            run_source(&format!(
                "void check(int n) {{ expect(n, 2); }}\nvoid main() {{ {body} }}"
            ))
        };
        assert!(run("setUp(() { check(2); }); test('helper', () { check(2); });").unwrap());
        assert!(!run("test('failing helper', () { check(3); });").unwrap());
        for body in ["check(2);", "group('register', () { check(2); });"] {
            let error = run(body).unwrap_err().to_string();
            assert!(
                error.starts_with("suite.dart:1:") && error.contains("expect"),
                "{error}"
            );
        }
    }

    #[test]
    fn reports_the_unknown_call_line_inside_parentheses() {
        let error = run_main("test('invalid', () { expect((\n  missing()\n), 0); });")
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("suite.dart:3:") && error.contains("missing"),
            "{error}"
        );
    }

    #[test]
    fn limits_recursion_through_groups_and_function_calls() {
        let error = run_main("group('recursive', () { main(); });").unwrap_err();
        assert!(
            error.to_string().contains("Dart call depth limit exceeded"),
            "{error}"
        );
    }

    #[test]
    fn rejects_late_registration_from_test_and_setup_callbacks() {
        for body in [
            "test('reenter', () { main(); });",
            "group('register', () {}); test('reenter', () { main(); });",
            "setUp(() { main(); }); test('registered', () {});",
        ] {
            assert!(!run_main(body).unwrap(), "{body}");
        }
    }
}
