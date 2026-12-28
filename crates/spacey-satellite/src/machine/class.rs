//! The instructions of classes (ES2015 14.5) and `super` (12.3.5). See
//! `docs/specs/2026-12-24-es2015-slice5-classes.md`.

use crate::compiler::bytecode::{Instruction, OpCode};
use crate::machine::context::is_constructor;
use crate::machine::function::{Called, FunctionImpl};
use crate::machine::interp::{Flow, count_operand as count, describe_key_value};
use crate::machine::property::PropertyDescriptor;
use crate::machine::realm::Intrinsic;
use crate::machine::{Context, ErrorKind, Gc, JsResult, Object, ObjectKind, Value};

/// The message of a read of a derived constructor's `this` before
/// `super()` binds it, or a return from it without a `this`.
pub(crate) const UNBOUND_THIS: &str = "Must call super constructor in derived class before accessing 'this' or returning from \
     derived constructor";

impl Context {
    /// Runs one of the class and `super` instructions, out of line so the
    /// interpreter's main dispatch stays small.
    #[inline(never)]
    pub(crate) fn step_class(
        &mut self,
        template: &crate::machine::code::Code,
        instruction: &Instruction,
    ) -> JsResult<Flow> {
        match instruction.opcode {
            OpCode::CreateClass => self.create_class(false)?,
            OpCode::CreateDerivedClass => self.create_class(true)?,
            OpCode::SetHomeObject => {
                let depth = count(instruction);
                let home = self.peek(depth).as_object().expect("a home object");
                let function = self.peek(0).as_object().expect("a method");
                set_home_object(function, home);
            }
            OpCode::DefineMethod => self.define_method(template, instruction, |v| {
                PropertyDescriptor::data(v, true, false, true)
            })?,
            OpCode::DefineMethodGetter => {
                self.define_method(template, instruction, |v| PropertyDescriptor {
                    get: Some(v),
                    enumerable: Some(false),
                    configurable: Some(true),
                    ..PropertyDescriptor::default()
                })?
            }
            OpCode::DefineMethodSetter => {
                self.define_method(template, instruction, |v| PropertyDescriptor {
                    set: Some(v),
                    enumerable: Some(false),
                    configurable: Some(true),
                    ..PropertyDescriptor::default()
                })?
            }
            OpCode::LoadHomeObject => {
                let home = self
                    .current_frame()
                    .callee
                    .and_then(home_object)
                    .map_or(Value::UNDEFINED, Value::object);
                self.push(home);
            }
            OpCode::GetSuperConstructor => {
                let function = self.peek(0).as_object().expect("the active function");
                let parent = function.prototype().map_or(Value::NULL, Value::object);
                self.set_peek(0, parent);
            }
            OpCode::SuperCall => {
                let base = self.vm.stack.len() - count(instruction) - 1;
                return self.super_construct(base);
            }
            OpCode::SuperCallSpread => {
                let argc = self.spread_arguments()?;
                let base = self.vm.stack.len() - argc - 1;
                return self.super_construct(base);
            }
            OpCode::SuperCallForward => {
                let frame = self.current_frame();
                let arguments = frame.call_base + 2..frame.stack_base;
                let base = self.vm.stack.len() - 1;
                self.vm.stack.extend_from_within(arguments);
                return self.super_construct(base);
            }
            OpCode::ThrowIfInitialized => {
                if !self.pop().is_uninitialized() {
                    return Err(self.throw_error(
                        ErrorKind::Reference,
                        "Super constructor may only be called once",
                    ));
                }
            }
            OpCode::SuperBase => {
                // A home object is ordinary, so this runs no script.
                let base = match self.peek(0).as_object() {
                    Some(home) => home.prototype().map_or(Value::NULL, Value::object),
                    None => Value::UNDEFINED,
                };
                self.set_peek(0, base);
            }
            OpCode::SuperGet => {
                let base = self.super_base(0)?;
                let key = self.key_operand(1)?;
                let receiver = self.peek(2);
                let value = self.get_with_receiver(base, key, receiver)?;
                self.pop_n(2);
                self.set_peek(0, value);
            }
            OpCode::SuperSet => {
                let base = self.super_base(1)?;
                let key = self.key_operand(2)?;
                let (receiver, value) = (self.peek(3), self.peek(0));
                // A refused assignment throws in strict code only (ES2015
                // 6.2.3.2 step 6.b).
                if !self.put(base, key, value, receiver)? && template.strict {
                    let message = format!(
                        "Cannot assign to property '{}' through 'super'",
                        describe_key_value(self.peek(2))
                    );
                    return Err(self.throw_error(ErrorKind::Type, &message));
                }
                self.pop_n(3);
                self.set_peek(0, value);
            }
            OpCode::DeleteSuper => {
                return Err(
                    self.throw_error(ErrorKind::Reference, "Unsupported reference to 'super'")
                );
            }
            OpCode::Dup3 => {
                let len = self.vm.stack.len();
                self.vm.stack.extend_from_within(len - 3..len);
            }
            OpCode::Rot5 => {
                let v = self.pop();
                let at = self.vm.stack.len() - 4;
                self.vm.stack.insert(at, v);
            }
            op => unreachable!("{op:?} is no class instruction"),
        }
        Ok(Flow::Next)
    }

    /// `CreateClass` and `CreateDerivedClass` (ES2015 14.5.14 steps 5-18):
    /// `[(heritage,) F] -> [F, proto]`.
    fn create_class(&mut self, derived: bool) -> JsResult<()> {
        let function = self.peek(0).as_object().expect("the class constructor");
        let (proto_parent, constructor_parent) = if derived {
            let heritage = self.peek(1);
            if heritage.is_null() {
                (None, self.realm.intrinsic(Intrinsic::FunctionPrototype))
            } else if !is_constructor(heritage) {
                let message = format!(
                    "Class extends value {} is not a constructor or null",
                    self.describe_callee(heritage)
                );
                return Err(self.throw_error(ErrorKind::Type, &message));
            } else {
                let heritage = heritage.as_object().expect("a constructor");
                let key = self.key("prototype");
                let parent = self.get(heritage, key)?;
                if !parent.is_object() && !parent.is_null() {
                    return Err(self.throw_error(
                        ErrorKind::Type,
                        "Class extends value does not have valid prototype property",
                    ));
                }
                (parent.as_object(), heritage)
            }
        } else {
            (
                Some(self.realm.intrinsic(Intrinsic::ObjectPrototype)),
                self.realm.intrinsic(Intrinsic::FunctionPrototype),
            )
        };
        let set = function.set_prototype(Some(constructor_parent));
        debug_assert!(set, "a fresh function takes any prototype");
        // Nothing from here on runs script; allocation never collects.
        let proto = self
            .heap
            .alloc(Object::new(proto_parent, ObjectKind::Ordinary));
        let key = self.key("prototype");
        let defined = function.define_own_property(
            key,
            PropertyDescriptor::data(Value::object(proto), false, false, false),
            &mut self.heap,
        );
        debug_assert!(defined, "a class constructor has no `prototype` yet");
        let key = self.key("constructor");
        let defined = proto.define_own_property(
            key,
            PropertyDescriptor::data(Value::object(function), true, false, true),
            &mut self.heap,
        );
        debug_assert!(defined, "a fresh object accepts new properties");
        set_home_object(function, proto);
        if derived {
            self.pop_n(1);
            self.set_peek(0, Value::object(function));
        }
        self.push(Value::object(proto));
        Ok(())
    }

    /// `DefineMethod` and its accessor forms: `[home, f] -> [home]`, or
    /// `[home, f, key] -> [home]` for a key computed at run time. A class's
    /// computed key may name a property that refuses the definition, such
    /// as a static `prototype`, which is a `TypeError`.
    fn define_method(
        &mut self,
        template: &crate::machine::code::Code,
        instruction: &Instruction,
        descriptor: impl FnOnce(Value) -> PropertyDescriptor,
    ) -> JsResult<()> {
        let named = instruction.operand.is_some();
        let (object_depth, value_depth) = if named { (1, 0) } else { (2, 1) };
        let key = if named {
            template.key(self, crate::machine::interp::index_operand(instruction))
        } else {
            self.key_operand(0)?
        };
        let object = self.peek(object_depth).as_object().expect("a home object");
        let desc = descriptor(self.peek(value_depth));
        if !self.define_property(object, key, desc)? {
            return Err(self.throw_error(
                ErrorKind::Type,
                "Cannot redefine a non-configurable property of a class",
            ));
        }
        self.pop_n(object_depth);
        Ok(())
    }

    /// The object a `super` reference at `depth` looks up from, which must
    /// not be `null` (ES2015 12.3.5.3, 6.2.3.1 step 4).
    fn super_base(&mut self, depth: usize) -> JsResult<Gc<Object>> {
        match self.peek(depth).as_object() {
            Some(base) => Ok(base),
            None => Err(self.throw_error(
                ErrorKind::Type,
                "Cannot read properties of null through 'super'",
            )),
        }
    }

    /// Constructs the parent constructor at `base + 0` with the arguments
    /// above it and the running frame's `new.target` (ES2015 12.3.5.1
    /// steps 6-8); its result, the new `this`, ends up on the stack.
    fn super_construct(&mut self, base: usize) -> JsResult<Flow> {
        let new_target = self
            .current_frame()
            .new_target
            .as_object()
            .expect("super() runs in a constructor call");
        if !is_constructor(self.vm.stack[base]) {
            let message = format!(
                "Super constructor {} is not a constructor",
                self.describe_callee(self.vm.stack[base])
            );
            return Err(self.throw_error(ErrorKind::Type, &message));
        }
        self.vm.stack.insert(base, Value::UNDEFINED);
        match self.begin_call(base, true, Some(new_target))? {
            Called::Returned(v) => {
                self.push(v);
                Ok(Flow::Next)
            }
            Called::Entered => Ok(Flow::Enter),
        }
    }

    /// Pops the frame of a derived constructor that returned `value`, and
    /// gives the call's result (ES2015 9.2.2 steps 13-15): `value` if it is
    /// an object, else the `this` binding; the errors are thrown in the
    /// caller.
    #[inline(never)]
    pub(crate) fn pop_derived_frame(&mut self, value: Value) -> JsResult<Value> {
        let slot = self
            .current_frame()
            .code
            .this_slot
            .expect("a derived constructor");
        let this = self.load_local(slot);
        let frame = self.pop_frame();
        if !frame.construct || value.is_object() {
            return Ok(value);
        }
        if !value.is_undefined() {
            return Err(self.throw_error(
                ErrorKind::Type,
                "Derived constructors may only return object or undefined",
            ));
        }
        if this.is_uninitialized() {
            return Err(self.throw_error(ErrorKind::Reference, UNBOUND_THIS));
        }
        Ok(this)
    }
}

/// A function's `[[HomeObject]]`, if it has one.
fn home_object(function: Gc<Object>) -> Option<Gc<Object>> {
    match &*function.kind() {
        ObjectKind::Function(data) => match &data.imp {
            FunctionImpl::Script { home, .. } => *home,
            FunctionImpl::Native { .. } | FunctionImpl::Bound { .. } => None,
        },
        _ => None,
    }
}

/// Sets the `[[HomeObject]]` of the script function `function`.
fn set_home_object(function: Gc<Object>, object: Gc<Object>) {
    if let ObjectKind::Function(data) = &mut *function.kind_mut()
        && let FunctionImpl::Script { home, .. } = &mut data.imp
    {
        *home = Some(object);
    }
}
