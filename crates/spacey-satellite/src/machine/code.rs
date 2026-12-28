// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Compiled code as one context runs it.
//!
//! A [`FunctionTemplate`] is immutable, knows no context and may cross
//! threads. [`Code`] is a context's heap cell for one: functions and frames
//! hold it by a [`Gc`] handle, which is copied without counting, and it
//! caches what the interpreter would otherwise work out from the template at
//! every use: the instructions in a compact form, interned names and string
//! constants, and the code of nested functions.

use std::cell::{Cell, OnceCell};
use std::mem::size_of;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use crate::compiler::{Constant, FunctionTemplate, Instruction, OpCode, Operand};
use crate::machine::cache::Site;
use crate::machine::heap::Marks;
use crate::machine::interp::ScriptSource;
use crate::machine::{Context, Gc, PropertyKey, Trace, Tracer, Value};

/// The site number of an instruction without one.
const NO_SITE: u16 = u16::MAX;

/// Whether `instruction` names a property and remembers where it was.
fn has_site(instruction: &Instruction) -> bool {
    instruction.operand.is_some()
        && matches!(
            instruction.opcode,
            OpCode::GetProperty | OpCode::SetProperty | OpCode::DefineField | OpCode::LoadGlobal
        )
}

/// An instruction in eight bytes, for the interpreter's fast path.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Op {
    pub(crate) code: OpCode,
    /// Which of the code's sites is the instruction's; [`NO_SITE`] if none.
    pub(crate) site: u16,
    /// The index, jump target or count of an operand that is one number; 0
    /// for no operand and for the others, whose instructions the fast path
    /// leaves to `Context::step`.
    pub(crate) operand: u32,
}

impl Op {
    fn new(instruction: &Instruction) -> Op {
        let operand = match instruction.operand {
            Some(Operand::Constant(n) | Operand::Property(n) | Operand::ArgCount(n)) => n,
            Some(Operand::Local(n) | Operand::Capture(n)) => u32::from(n),
            Some(Operand::Jump(target)) => {
                u32::try_from(target).expect("jump targets are not negative")
            }
            Some(Operand::Leave { .. } | Operand::Eval { .. } | Operand::With { .. }) | None => 0,
        };
        Op {
            code: instruction.opcode,
            site: NO_SITE,
            operand,
        }
    }

    /// The operand as an index.
    #[inline(always)]
    pub(crate) fn index(self) -> usize {
        self.operand as usize
    }
}

/// What has been made of a constant so far.
#[derive(Default)]
struct Cached {
    /// The value `LoadConst` pushes, for a number or string.
    value: Cell<Option<Value>>,
    /// The property key a string names.
    key: Cell<Option<PropertyKey>>,
    /// The code of a function.
    code: Cell<Option<Gc<Code>>>,
}

/// A [`FunctionTemplate`] in one context (see the
/// [module documentation](self)), which it dereferences to.
pub(crate) struct Code {
    template: Arc<FunctionTemplate>,
    /// The script the code came from.
    pub(crate) script: Rc<ScriptSource>,
    ops: OnceCell<Box<[Op]>>,
    /// One entry per constant, made when the first is asked for.
    cached: OnceCell<Box<[Cached]>>,
    /// The inline caches, made when the first is filled.
    sites: OnceCell<Box<[Site]>>,
}

impl Deref for Code {
    type Target = FunctionTemplate;

    fn deref(&self) -> &FunctionTemplate {
        &self.template
    }
}

impl Code {
    pub(crate) fn new(template: Arc<FunctionTemplate>, script: Rc<ScriptSource>) -> Code {
        Code {
            template,
            script,
            ops: OnceCell::new(),
            cached: OnceCell::new(),
            sites: OnceCell::new(),
        }
    }

    /// The template, shared with other contexts and tables keyed by it.
    pub(crate) fn template(&self) -> &Arc<FunctionTemplate> {
        &self.template
    }

    /// The instructions, one for each of the template's.
    pub(crate) fn ops(&self) -> &[Op] {
        self.ops.get_or_init(|| {
            let instructions = &self.template.code.instructions;
            crate::machine::heap::report_external_growth(instructions.len() * size_of::<Op>());
            let mut sites = 0;
            let numbered = instructions.iter().map(|instruction| {
                let mut op = Op::new(instruction);
                if has_site(instruction) && sites < NO_SITE {
                    op.site = sites;
                    sites += 1;
                }
                op
            });
            numbered.collect()
        })
    }

    /// The inline cache of `op`, if it has one that may be filled.
    #[inline]
    pub(crate) fn site(&self, op: Op) -> Option<&Site> {
        self.sites.get()?.get(usize::from(op.site))
    }

    /// The inline cache of the instruction at `pc`, to be filled after it
    /// missed, unless it does so too often.
    pub(crate) fn site_at(&self, pc: usize) -> Option<&Site> {
        let ops = self.ops();
        let site = ops[pc].site;
        if site == NO_SITE {
            return None;
        }
        let sites = self.sites.get_or_init(|| {
            let count = ops.iter().filter(|op| op.site != NO_SITE).count();
            crate::machine::heap::report_external_growth(count * size_of::<Site>());
            (0..count).map(|_| Site::default()).collect()
        });
        sites.get(usize::from(site)).filter(|site| site.may_fill())
    }

    fn cached(&self, index: usize) -> &Cached {
        let cached = self.cached.get_or_init(|| {
            let count = self.template.code.constants.len();
            crate::machine::heap::report_external_growth(count * size_of::<Cached>());
            (0..count).map(|_| Cached::default()).collect()
        });
        &cached[index]
    }

    /// The property key that string constant `index` names.
    #[inline]
    pub(crate) fn key(&self, cx: &mut Context, index: usize) -> PropertyKey {
        if let Some(key) = self.cached(index).key.get() {
            return key;
        }
        let Constant::String(name) = &self.template.code.constants[index] else {
            panic!("constant {index} names no property");
        };
        let key = cx.key(name);
        self.cached(index).key.set(Some(key));
        key
    }

    /// The value of constant `index`, if it is a number or a string.
    #[inline]
    pub(crate) fn value(&self, cx: &mut Context, index: usize) -> Option<Value> {
        if let Some(value) = self.cached(index).value.get() {
            return Some(value);
        }
        let value = match &self.template.code.constants[index] {
            Constant::Number(n) => Value::number(*n),
            Constant::String(s) => Value::string(cx.intern(s)),
            Constant::StringUnits(units) => Value::string(cx.intern_units(units)),
            _ => return None,
        };
        self.cached(index).value.set(Some(value));
        Some(value)
    }

    /// The code of the function that is constant `index`: the same for
    /// every closure made of it here.
    pub(crate) fn function(&self, cx: &mut Context, index: usize) -> Gc<Code> {
        if let Some(code) = self.cached(index).code.get() {
            return code;
        }
        let Constant::Function(template) = &self.template.code.constants[index] else {
            panic!("constant {index} is not a function");
        };
        let code = cx
            .heap
            .alloc(Code::new(Arc::clone(template), Rc::clone(&self.script)));
        self.cached(index).code.set(Some(code));
        code
    }
}

impl Trace for Code {
    fn trace(&self, tracer: &mut Tracer) {
        for cached in self.cached.get().into_iter().flatten() {
            if let Some(value) = cached.value.get() {
                tracer.mark_value(value);
            }
            match cached.key.get() {
                Some(PropertyKey::String(s)) => tracer.mark(s),
                Some(PropertyKey::Symbol(s)) => tracer.mark(s),
                Some(PropertyKey::Index(_)) | None => {}
            }
            if let Some(code) = cached.code.get() {
                tracer.mark(code);
            }
        }
    }

    fn external_bytes(&self) -> usize {
        self.ops.get().map_or(0, |ops| size_of_val::<[Op]>(ops))
            + self
                .cached
                .get()
                .map_or(0, |cached| size_of_val::<[Cached]>(cached))
            + self
                .sites
                .get()
                .map_or(0, |sites| size_of_val::<[Site]>(sites))
    }

    fn has_weak(&self) -> bool {
        self.sites.get().is_some()
    }

    fn prune_weak(&self, marks: &Marks) {
        for site in self.sites.get().into_iter().flatten() {
            site.prune(marks);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::Compiler;
    use crate::parser::Parser;

    fn code_of(cx: &mut Context, source: &str) -> Gc<Code> {
        let program = Parser::new(source).parse_program().unwrap();
        let template = Compiler::new().compile_script(&program).unwrap();
        let script = Rc::new(ScriptSource {
            name: "t.js".to_owned(),
            line: 1,
            text: source.into(),
        });
        cx.heap.alloc(Code::new(Arc::new(template), script))
    }

    fn constant(code: &Code, is: impl Fn(&Constant) -> bool) -> usize {
        code.code.constants.iter().position(is).unwrap()
    }

    #[test]
    fn test_ops_mirror_the_instructions() {
        assert_eq!(size_of::<Op>(), 8);
        let mut cx = Context::new();
        let code = code_of(&mut cx, "for (var i = 0; i < 3; i++) { f(i, 1); }");
        let instructions = &code.code.instructions;
        assert_eq!(code.ops().len(), instructions.len());
        for (op, instruction) in code.ops().iter().zip(instructions) {
            assert_eq!(op.code, instruction.opcode);
            if let Some(Operand::Jump(target)) = instruction.operand {
                assert_eq!(op.index(), target as usize);
            }
        }
        assert!(std::ptr::eq(code.ops(), code.ops()));
    }

    #[test]
    fn test_constants_are_made_once_and_survive_collection() {
        let mut cx = Context::new();
        let code = code_of(&mut cx, "o.name; 'text'; 7; /x/; (function f() {});");
        let name = constant(&code, |c| *c == Constant::String("name".into()));
        let text = constant(&code, |c| *c == Constant::String("text".into()));
        let number = constant(&code, |c| *c == Constant::Number(7.0));
        let regexp = constant(&code, |c| matches!(c, Constant::RegExp { .. }));
        let function = constant(&code, |c| matches!(c, Constant::Function(_)));
        let made = (
            code.key(&mut cx, name),
            code.value(&mut cx, text),
            code.function(&mut cx, function),
        );
        assert_eq!(code.value(&mut cx, number), Some(Value::number(7.0)));
        assert_eq!(code.value(&mut cx, regexp), None);
        // A frame keeps its code alive, and that what the code caches.
        cx.push_frame(code);
        cx.collect_garbage();
        assert_eq!(code.key(&mut cx, name), cx.key("name"));
        assert_eq!(code.value(&mut cx, text), made.1);
        assert_eq!(code.key(&mut cx, name), made.0);
        assert!(code.function(&mut cx, function) == made.2);
        assert_eq!(made.2.name.as_deref(), Some("f"));
        assert!(code.external_bytes() > 0);
        cx.pop_frame();
    }

    #[test]
    #[should_panic(expected = "is not a function")]
    fn test_function_of_another_constant_panics() {
        let mut cx = Context::new();
        let code = code_of(&mut cx, "'text';");
        code.function(&mut cx, 0);
    }
}
