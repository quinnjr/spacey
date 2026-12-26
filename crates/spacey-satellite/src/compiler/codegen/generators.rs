//! Code generation for generators (ES2015 14.4), `yield` and `yield*`, and
//! for `await` in async functions (ES2017 14.6). A generator's body starts
//! with [`OpCode::GeneratorStart`], emitted after its prologue by
//! `compile_function_body`; an async function's code starts with
//! [`OpCode::AsyncStart`].

use super::*;

impl Compiler<'_> {
    /// A YieldExpression: `[] -> [received]`.
    ///
    /// `yield v` is `v; Yield`. `yield* e` is `e; GetIterator; undefined;
    /// YieldDelegate`, which runs once for each resumption until the
    /// delegate is done and leaves its last value.
    pub(super) fn compile_yield(&mut self, expr: &YieldExpression) -> Result<(), Error> {
        if self.state.kind != TemplateKind::Generator {
            return Err(Error::InternalError("yield outside a generator".into()));
        }
        match &expr.argument {
            Some(argument) => self.compile_expression(argument)?,
            None => {
                self.emit(Instruction::simple(OpCode::LoadUndefined));
            }
        }
        if expr.delegate {
            self.emit(Instruction::simple(OpCode::GetIterator));
            self.emit(Instruction::simple(OpCode::LoadUndefined));
            self.emit(Instruction::simple(OpCode::YieldDelegate));
        } else {
            self.emit(Instruction::simple(OpCode::Yield));
        }
        Ok(())
    }

    /// An AwaitExpression: `[] -> [received]`, `argument; Await`.
    pub(super) fn compile_await(&mut self, argument: &Expression) -> Result<(), Error> {
        if !self.state.is_async {
            return Err(Error::InternalError(
                "await outside an async function".into(),
            ));
        }
        self.compile_expression(argument)?;
        self.emit(Instruction::simple(OpCode::Await));
        Ok(())
    }
}
