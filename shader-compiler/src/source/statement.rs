//! Writes statements.

use super::assemble::Id;
use super::compile::{Compiler, Inlined, Symbol};
use super::tree::{Expression, Loop, Statement, StatementKind};
use super::types::{Scalar, Type};
use super::value::Operand;
use super::{Dialect, Place, Result, fault};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

impl Compiler<'_> {
    /// Starts the block `label`.
    pub fn label(&mut self, label: Id) {
        self.branch(label);
        self.effect(248, &[label]);
        self.code.is_ended = false;
    }

    pub fn branch(&mut self, label: Id) {
        if !self.code.is_ended {
            self.effect(249, &[label]);
            self.code.is_ended = true;
        }
    }

    pub fn branch_if(&mut self, condition: &Operand, yes: Id, no: Id) {
        self.effect(250, &[condition.id(), yes, no]);
        self.code.is_ended = true;
    }

    /// Writes statements one after another and keeps what is wrong in each.
    pub fn statements(&mut self, statements: &[Statement]) {
        for statement in statements {
            let done = self.statement(statement);
            self.note(done);
        }
    }

    fn scoped(&mut self, work: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        self.scopes.push(BTreeMap::new());
        let depth = self.scopes.len();
        if let Some(inlined) = &mut self.code.inlined {
            inlined.depth += 1;
        }
        let done = work(self);
        self.scopes.truncate(depth - 1);
        if let Some(inlined) = &mut self.code.inlined {
            inlined.depth -= 1;
        }
        done
    }

    fn statement(&mut self, statement: &Statement) -> Result<()> {
        let place = statement.place;
        if self.code.is_ended {
            let label = self.module.id();
            self.label(label);
        }
        match &statement.kind {
            StatementKind::Block(inner) => {
                self.scopes.push(BTreeMap::new());
                self.statements(inner);
                self.scopes.pop();
                Ok(())
            }
            StatementKind::Declare(declaration) => self.declare_variables(declaration, false),
            StatementKind::Alias(of, name) => {
                let of = self.resolve(of)?;
                let of = self.arrayed(of, &name.dimensions)?;
                self.define(&name.name, Symbol::Type(of));
                Ok(())
            }
            StatementKind::Express(expression) => self.expression(expression).map(|_| ()),
            StatementKind::If(condition, yes, no) => self.branches(condition, yes, no.as_deref()),
            StatementKind::For(parts) => match self.dialect {
                Dialect::Glsl => self.scoped(|compiler| compiler.repeat(parts)),
                Dialect::Hlsl => self.repeat(parts),
            },
            StatementKind::DoWhile(body, condition) => {
                let [head, next, after] = [(); 3].map(|()| self.module.id());
                self.label(head);
                self.looped(body, next, after)?;
                self.label(next);
                let condition = self.condition(condition)?;
                self.branch_if(&condition, head, after);
                self.label(after);
                Ok(())
            }
            StatementKind::Switch(value, body) => self.switch(value, body, place),
            StatementKind::Case(_) => fault(place, "a case belongs into a switch"),
            StatementKind::Return(value) => self.give_back(value.as_ref(), place),
            StatementKind::Break => match self.code.breaks.last().copied() {
                Some(label) => {
                    self.branch(label);
                    Ok(())
                }
                None => fault(place, "there is nothing to break out of"),
            },
            StatementKind::Continue => match self.code.continues.last().copied() {
                Some(label) => {
                    self.branch(label);
                    Ok(())
                }
                None => fault(place, "there is no loop to continue"),
            },
            StatementKind::Discard => {
                match self.dialect {
                    Dialect::Hlsl => self.effect(5380, &[]),
                    Dialect::Glsl => {
                        self.effect(252, &[]);
                        self.code.is_ended = true;
                    }
                }
                Ok(())
            }
        }
    }

    fn branches(
        &mut self,
        condition: &Expression,
        yes: &Statement,
        no: Option<&Statement>,
    ) -> Result<()> {
        let condition = self.condition(condition)?;
        let [first, second, after] = [(); 3].map(|()| self.module.id());
        self.branch_if(&condition, first, if no.is_some() { second } else { after });
        for (label, body) in [(first, Some(yes)), (second, no)] {
            if let Some(body) = body {
                self.label(label);
                self.scoped(|compiler| compiler.statement(body))?;
                self.branch(after);
            }
        }
        self.label(after);
        Ok(())
    }

    fn looped(&mut self, body: &Statement, next: Id, after: Id) -> Result<()> {
        self.code.breaks.push(after);
        self.code.continues.push(next);
        let done = self.scoped(|compiler| compiler.statement(body));
        self.code.breaks.pop();
        self.code.continues.pop();
        self.branch(next);
        done
    }

    fn repeat(&mut self, parts: &Loop) -> Result<()> {
        if let Some(first) = &parts.first {
            self.statement(first)?;
        }
        let [head, body, next, after] = [(); 4].map(|()| self.module.id());
        self.label(head);
        match parts.condition.as_ref().map(|condition| &condition.kind) {
            Some(StatementKind::Express(condition)) => {
                let condition = self.condition(condition)?;
                self.branch_if(&condition, body, after);
            }
            Some(StatementKind::Declare(declaration)) => {
                self.declare_variables(declaration, false)?;
                let name = &declaration.names[0];
                let operand = self.named(&name.name, name.place)?;
                let value = self.load(&operand, name.place)?;
                let condition = self.recast(&value, Scalar::Bool);
                self.branch_if(&condition, body, after);
            }
            _ => {}
        }
        self.label(body);
        self.looped(&parts.body, next, after)?;
        self.label(next);
        if let Some(step) = &parts.after {
            self.expression(step)?;
        }
        self.branch(head);
        self.label(after);
        Ok(())
    }

    fn switch(&mut self, value: &Expression, body: &[Statement], place: Place) -> Result<()> {
        let value = self.value(value)?;
        let is_integer = value
            .of
            .numeric()
            .is_some_and(|numeric| numeric.count() == 1 && !numeric.of.is_float());
        if !is_integer {
            return fault(place, "a switch needs an integer");
        }
        let value = self.recast(&value, Scalar::Int);
        let after = self.module.id();
        let mut default = after;
        let mut labels = Vec::new();
        let mut cases = Vec::new();
        for statement in body {
            if let StatementKind::Case(number) = &statement.kind {
                let label = self.module.id();
                labels.push(label);
                match number {
                    Some(number) => {
                        let number = self.known_number(number)?;
                        if cases.chunks_exact(2).any(|case: &[u32]| case[0] == number) {
                            return fault(statement.place, "a case is there twice");
                        }
                        cases.extend([number, label]);
                    }
                    None => default = label,
                }
            }
        }
        let operands = [&[value.id(), default], &cases[..]].concat();
        self.effect(251, &operands);
        self.code.is_ended = true;
        self.code.breaks.push(after);
        let mut labels = labels.into_iter();
        let done = self.scoped(|compiler| {
            for statement in body {
                if let StatementKind::Case(_) = statement.kind {
                    if let Some(label) = labels.next() {
                        compiler.label(label);
                    }
                    continue;
                }
                let done = compiler.statement(statement);
                compiler.note(done);
            }
            Ok(())
        });
        self.code.breaks.pop();
        self.branch(after);
        self.label(after);
        done
    }

    fn give_back(&mut self, value: Option<&Expression>, place: Place) -> Result<()> {
        if let Some(Inlined {
            target: Some((target, after)),
            ..
        }) = &self.code.inlined
        {
            let (target, after) = (target.clone(), *after);
            match (value, &target.of) {
                (None, Type::Void) => {}
                (None, _) => return fault(place, "a value has to be returned"),
                (Some(value), Type::Void) => {
                    self.expression(value)?;
                }
                (Some(value), of) => {
                    let given = self.expression(value)?;
                    let given = self.opened(&given);
                    let given = self.convert(&given, of, place)?;
                    self.store(&target, &given, place)?;
                }
            }
            self.branch(after);
            return Ok(());
        }
        if let Some(Inlined { depth, .. }) = &self.code.inlined {
            if *depth > 0 {
                return fault(
                    place,
                    "a function that gives resources can only return at its end",
                );
            }
            let given = match value {
                Some(value) => self.expression(value)?,
                None => Operand::nothing(),
            };
            if let Some(inlined) = &mut self.code.inlined {
                inlined.value = Some(given);
            }
            return Ok(());
        }
        let of = self.code.result.clone().unwrap_or(Type::Void);
        match (value, of) {
            (None, Type::Void) => self.effect(253, &[]),
            (Some(value), of) if of != Type::Void => {
                let given = self.expression(value)?;
                let given = self.opened(&given);
                let given = self.convert(&given, &of, place)?;
                self.effect(254, &[given.id()]);
            }
            (Some(value), _) => {
                self.expression(value)?;
                self.effect(253, &[]);
            }
            (None, _) => return fault(place, "a value has to be returned"),
        }
        self.code.is_ended = true;
        Ok(())
    }
}
