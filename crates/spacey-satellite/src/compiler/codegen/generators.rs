//! Code generation for generators (ES2015 14.4): `yield` and `yield*`. A
//! generator's body starts with [`OpCode::GeneratorStart`], emitted after
//! its prologue by `compile_function_body`.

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
}
