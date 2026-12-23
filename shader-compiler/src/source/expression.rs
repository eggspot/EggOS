//! Computes expressions.

use super::compile::Compiler;
use super::tree::{Expression, ExpressionKind};
use super::types::{Numeric, Scalar, Shape, Type};
use super::value::{Held, Operand, code, float_bits};
use super::{Dialect, Place, Result, fault};
use alloc::vec::Vec;

/// The instruction of an operation for truth values, integers without and with a sign, and
/// floats.
pub(crate) fn operation(mark: &str, of: Scalar) -> Option<u16> {
    let [truth, unsigned, signed, float] = match mark {
        "+" => [0, code::ADD, code::ADD, code::FLOAT_ADD],
        "-" => [0, code::SUBTRACT, code::SUBTRACT, code::FLOAT_SUBTRACT],
        "*" => [0, code::MULTIPLY, code::MULTIPLY, code::FLOAT_MULTIPLY],
        "/" => [
            0,
            code::UNSIGNED_DIVIDE,
            code::SIGNED_DIVIDE,
            code::FLOAT_DIVIDE,
        ],
        "%" => [0, 137, 138, 140],
        "&" => [0, 199, 199, 0],
        "|" => [0, 197, 197, 0],
        "^" => [0, 198, 198, 0],
        "<<" => [0, code::SHIFT_LEFT, code::SHIFT_LEFT, 0],
        ">>" => [0, code::SHIFT_RIGHT, code::SHIFT_RIGHT_SIGNED, 0],
        "<" => [0, 176, 177, 184],
        ">" => [0, 172, 173, 186],
        "<=" => [0, 178, 179, 188],
        ">=" => [0, 174, 175, 190],
        "==" => [
            code::LOGICAL_EQUAL,
            code::EQUAL,
            code::EQUAL,
            code::FLOAT_EQUAL,
        ],
        "!=" => [
            code::LOGICAL_NOT_EQUAL,
            code::NOT_EQUAL,
            code::NOT_EQUAL,
            code::FLOAT_NOT_EQUAL,
        ],
        _ => return None,
    };
    let opcode = match of {
        Scalar::Bool => truth,
        of if of.is_float() => float,
        of if of.is_signed() => signed,
        _ => unsigned,
    };
    (opcode != 0).then_some(opcode)
}

fn is_relation(mark: &str) -> bool {
    matches!(mark, "<" | ">" | "<=" | ">=" | "==" | "!=")
}

/// Whether computing it changes nothing and calls nothing.
fn is_pure(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Integer { .. }
        | ExpressionKind::Float { .. }
        | ExpressionKind::Truth(_)
        | ExpressionKind::Text(_)
        | ExpressionKind::Name(_) => true,
        ExpressionKind::Unary(mark, inner) => !matches!(*mark, "++" | "--") && is_pure(inner),
        ExpressionKind::Binary(_, a, b) | ExpressionKind::Index(a, b) => is_pure(a) && is_pure(b),
        ExpressionKind::Choose(parts) => parts.iter().all(is_pure),
        ExpressionKind::Construct(_, parts)
        | ExpressionKind::Sequence(parts)
        | ExpressionKind::List(parts) => parts.iter().all(is_pure),
        ExpressionKind::Member(inner, _) | ExpressionKind::Cast(_, inner) => is_pure(inner),
        ExpressionKind::After(..)
        | ExpressionKind::Assign(..)
        | ExpressionKind::Call(..)
        | ExpressionKind::Method(..) => false,
    }
}

impl Compiler<'_> {
    /// The value of an expression, read from its place when it has one.
    pub fn value(&mut self, expression: &Expression) -> Result<Operand> {
        let operand = self.expression(expression)?;
        let operand = self.opened(&operand);
        self.load(&operand, expression.place)
    }

    /// A condition as one truth value.
    pub fn condition(&mut self, expression: &Expression) -> Result<Operand> {
        let value = self.value(expression)?;
        let Some(numeric) = value.of.numeric() else {
            return fault(expression.place, "a condition is a truth value");
        };
        if self.dialect == Dialect::Glsl && value.of != Type::scalar(Scalar::Bool) {
            return fault(expression.place, "a condition is a truth value");
        }
        let value = self.recast(&value, Scalar::Bool);
        Ok(match numeric.count() {
            1 => self.part(&value, 0),
            _ => self.emitted(code::ANY, Type::scalar(Scalar::Bool), &[value.id()]),
        })
    }

    /// A number that has to be known while compiling.
    pub fn known_number(&mut self, expression: &Expression) -> Result<u32> {
        let value = self.value(expression)?;
        match (value.known(), value.of.numeric()) {
            (Some(bits), Some(numeric)) if numeric.count() == 1 => {
                let bits = bits.clone();
                Ok(match numeric.of.is_float() {
                    true => crate::fold::float_value(bits[0], numeric.of.width()) as u32,
                    false => bits[0] as u32,
                })
            }
            _ => fault(expression.place, "this has to be a constant"),
        }
    }

    /// The operand of an expression: a place where it names one.
    pub fn expression(&mut self, expression: &Expression) -> Result<Operand> {
        let place = expression.place;
        match &expression.kind {
            ExpressionKind::Integer { bits, of } => Ok(self.constant(Type::scalar(*of), [*bits])),
            ExpressionKind::Float { value, of } => {
                let of = match (self.dialect, *of) {
                    (Dialect::Hlsl, Scalar::Half) => Scalar::Float,
                    (_, of) => of,
                };
                Ok(self.constant(Type::scalar(of), [float_bits(*value, of)]))
            }
            ExpressionKind::Truth(value) => Ok(self.truth(*value)),
            ExpressionKind::Text(text) => Ok(Operand {
                of: Type::Text,
                held: Held::Text(text.clone()),
            }),
            ExpressionKind::Name(name) => self.named(name, place),
            ExpressionKind::Unary(mark @ ("++" | "--"), inner) => {
                self.changed(mark, inner, place).map(|(_, after)| after)
            }
            ExpressionKind::After(mark, inner) => {
                self.changed(mark, inner, place).map(|(before, _)| before)
            }
            ExpressionKind::Unary(mark, inner) => {
                let value = self.value(inner)?;
                self.unary(mark, &value, place)
            }
            ExpressionKind::Binary(mark @ ("&&" | "||"), a, b) => self.logical(mark, a, b, place),
            ExpressionKind::Binary(mark, a, b) => {
                let a = self.value(a)?;
                let b = self.value(b)?;
                self.binary(mark, &a, &b, place)
            }
            ExpressionKind::Assign(operation, target, value) => {
                self.assign(*operation, target, value, place)
            }
            ExpressionKind::Choose(parts) => self.choose(parts, place),
            ExpressionKind::Sequence(parts) => {
                let mut last = Operand::nothing();
                for part in parts {
                    last = self.expression(part)?;
                }
                Ok(last)
            }
            ExpressionKind::Call(name, arguments) => {
                let arguments = self.operands(arguments)?;
                self.call_named(name, arguments, place)
            }
            ExpressionKind::Construct(of, arguments) => {
                let of = self.resolve(of)?;
                let arguments = self.operands(arguments)?;
                match self.dialect {
                    Dialect::Glsl => crate::glsl::functions::construct(self, of, &arguments, place),
                    Dialect::Hlsl => {
                        crate::hlsl::functions::construct(self, &of, &arguments, place)
                    }
                }
            }
            ExpressionKind::Method(object, name, arguments) => {
                let object = self.expression(object)?;
                let arguments = self.operands(arguments)?;
                self.call_method(&object, name, arguments, place)
            }
            ExpressionKind::Member(whole, name) => {
                let whole = self.expression(whole)?;
                self.member(&whole, name, place)
            }
            ExpressionKind::Index(whole, index) => {
                if let Some(texel) = crate::hlsl::methods::texel_of_level(self, whole, index)? {
                    return Ok(texel);
                }
                let whole = self.expression(whole)?;
                let index = self.value(index)?;
                self.element(&whole, &index, place)
            }
            ExpressionKind::Cast(of, inner) => {
                let of = self.resolve(of)?;
                let value = self.expression(inner)?;
                self.cast(&value, &of, place)
            }
            ExpressionKind::List(parts) => Ok(Operand {
                of: Type::Void,
                held: Held::List(self.operands(parts)?),
            }),
        }
    }

    fn operands(&mut self, expressions: &[Expression]) -> Result<Vec<Operand>> {
        expressions
            .iter()
            .map(|expression| self.expression(expression))
            .collect()
    }

    /// Adds one to a place, or takes one from it: what it was before and after.
    fn changed(
        &mut self,
        mark: &str,
        inner: &Expression,
        place: Place,
    ) -> Result<(Operand, Operand)> {
        let target = self.expression(inner)?;
        let before = self.load(&target, place)?;
        let Some(numeric) = before.of.numeric() else {
            return fault(place, "only numbers count up and down");
        };
        let one = self.repeated(numeric, 1.0);
        let after = self.binary(&mark[..1], &before, &one, place)?;
        self.store(&target, &after, place)?;
        Ok((before, after))
    }

    pub fn unary(&mut self, mark: &str, value: &Operand, place: Place) -> Result<Operand> {
        let Some(numeric) = value.of.numeric() else {
            return fault(place, alloc::format!("'{mark}' needs a number"));
        };
        let is_hlsl = self.dialect == Dialect::Hlsl;
        match mark {
            "!" => {
                if !is_hlsl && numeric != Numeric::vector(Scalar::Bool, 1) {
                    return fault(place, "'!' needs a truth value");
                }
                let truth = self.recast(value, Scalar::Bool);
                let of = numeric.with(Scalar::Bool);
                Ok(self.operate(code::LOGICAL_NOT, of, &[&truth]))
            }
            _ if numeric.of == Scalar::Bool => {
                if !is_hlsl {
                    return fault(place, alloc::format!("'{mark}' needs a number"));
                }
                let number = self.recast(value, Scalar::Int);
                self.unary(mark, &number, place)
            }
            "+" => Ok(value.clone()),
            "~" if numeric.of.is_float() => fault(place, "'~' needs an integer"),
            "~" => Ok(self.operate(200, numeric, &[value])),
            _ => {
                let opcode = match numeric.of.is_float() {
                    true => code::FLOAT_NEGATE,
                    false => code::NEGATE,
                };
                Ok(self.operate(opcode, numeric, &[value]))
            }
        }
    }

    /// `&&` and `||`. In GLSL the second side is left out when the first one settles it.
    fn logical(
        &mut self,
        mark: &str,
        a: &Expression,
        b: &Expression,
        place: Place,
    ) -> Result<Operand> {
        if self.dialect == Dialect::Hlsl {
            let a = self.value(a)?;
            let b = self.value(b)?;
            return self.binary(mark, &a, &b, place);
        }
        let first = self.condition(a)?;
        if is_pure(b) {
            let second = self.condition(b)?;
            return self.binary(mark, &first, &second, place);
        }
        let result = self.temporary(&Type::scalar(Scalar::Bool));
        self.store(&result, &first, place)?;
        let [further, after] = [(); 2].map(|()| self.module.id());
        match mark {
            "&&" => self.branch_if(&first, further, after),
            _ => self.branch_if(&first, after, further),
        }
        self.label(further);
        let second = self.condition(b)?;
        self.store(&result, &second, place)?;
        self.branch(after);
        self.label(after);
        self.load(&result, place)
    }

    fn choose(&mut self, parts: &[Expression; 3], place: Place) -> Result<Operand> {
        let [condition, yes, no] = parts;
        if self.dialect == Dialect::Glsl && !(is_pure(yes) && is_pure(no)) {
            return self.choose_by_branch(condition, yes, no, place);
        }
        let condition = match self.dialect {
            Dialect::Glsl => self.condition(condition)?,
            Dialect::Hlsl => {
                let value = self.value(condition)?;
                if value.of.numeric().is_none() {
                    return fault(place, "a condition is a truth value");
                }
                self.recast(&value, Scalar::Bool)
            }
        };
        let (yes, no) = (self.value(yes)?, self.value(no)?);
        let (mut yes, mut no) = self.alike(&yes, &no, place)?;
        let Some(numeric) = yes.of.numeric() else {
            let operands = [condition.id(), yes.id(), no.id()];
            return Ok(self.emitted(code::SELECT, yes.of.clone(), &operands));
        };
        let wanted = condition.numeric();
        if numeric.count() == 1 && wanted.count() > 1 {
            yes = self.spread(&yes, wanted);
            no = self.spread(&no, wanted);
        }
        let numeric = yes.numeric();
        let condition = match wanted.count() {
            1 => condition,
            count if count > numeric.count() => self.cast(
                &condition,
                &Type::Numeric(numeric.with(Scalar::Bool)),
                place,
            )?,
            count if count == numeric.count() => condition,
            _ => return fault(place, "the condition and what it chooses don't fit"),
        };
        Ok(self.operate(code::SELECT, numeric, &[&condition, &yes, &no]))
    }

    fn choose_by_branch(
        &mut self,
        condition: &Expression,
        yes: &Expression,
        no: &Expression,
        place: Place,
    ) -> Result<Operand> {
        let condition = self.condition(condition)?;
        let [first, second, after] = [(); 3].map(|()| self.module.id());
        self.branch_if(&condition, first, second);
        self.label(first);
        let yes = self.value(yes)?;
        let outer = core::mem::take(&mut self.code.words);
        self.code.is_ended = true;
        self.label(second);
        let no = self.value(no)?;
        let mut other = core::mem::replace(&mut self.code.words, outer);
        let Some(of) = self.common(&yes.of, &no.of) else {
            return fault(place, "the two sides of a choice have different types");
        };
        let result = self.temporary(&of);
        let yes = self.convert(&yes, &of, place)?;
        self.store(&result, &yes, place)?;
        self.branch(after);
        self.code.words.append(&mut other);
        self.code.is_ended = false;
        let no = self.convert(&no, &of, place)?;
        self.store(&result, &no, place)?;
        self.branch(after);
        self.label(after);
        self.load(&result, place)
    }

    /// The type two values are both turned into.
    pub fn common(&self, a: &Type, b: &Type) -> Option<Type> {
        if a.is_like(b) {
            return Some(a.clone());
        }
        let (x, y) = (a.numeric()?, b.numeric()?);
        let shape = self.common_shape(x.shape, y.shape)?;
        let of = x.of.max(y.of);
        let is_mixed = x.of != y.of && x.of.min(y.of) == Scalar::Bool;
        match self.dialect == Dialect::Glsl && is_mixed {
            true => None,
            false => Some(Type::Numeric(Numeric { of, shape })),
        }
    }

    fn common_shape(&self, a: Shape, b: Shape) -> Option<Shape> {
        match (a, b) {
            _ if a == b => Some(a),
            (Shape::Scalar, other) | (other, Shape::Scalar) => Some(other),
            _ if self.dialect == Dialect::Glsl => None,
            (Shape::Vector(a), Shape::Vector(b)) => Some(Shape::Vector(a.min(b))),
            (
                Shape::Matrix { vectors, length },
                Shape::Matrix {
                    vectors: v,
                    length: l,
                },
            ) => Some(Shape::Matrix {
                vectors: vectors.min(v),
                length: length.min(l),
            }),
            (matrix, vector) | (vector, matrix)
                if matches!(matrix, Shape::Matrix { .. })
                    && Numeric {
                        of: Scalar::Int,
                        shape: matrix,
                    }
                    .count()
                        == Numeric {
                            of: Scalar::Int,
                            shape: vector,
                        }
                        .count() =>
            {
                Some(vector)
            }
            _ => None,
        }
    }

    /// Both values as their common type.
    pub fn alike(&mut self, a: &Operand, b: &Operand, place: Place) -> Result<(Operand, Operand)> {
        let Some(of) = self.common(&a.of, &b.of) else {
            let text = alloc::format!("'{}' and '{}' don't fit", a.of.said(), b.of.said());
            return fault(place, text);
        };
        Ok((self.cast(a, &of, place)?, self.cast(b, &of, place)?))
    }

    /// Whether two values of any type are the same, as one truth value.
    fn same(&mut self, a: &Operand, b: &Operand, place: Place) -> Result<Operand> {
        let truth = Type::scalar(Scalar::Bool);
        let scalars = a.of.scalars();
        if scalars.is_empty() || !a.of.is_like(&b.of) {
            return fault(place, "these can't be compared");
        }
        let mut all: Option<Operand> = None;
        for (index, &of) in (0..).zip(&scalars) {
            let pair = [self.part(a, index), self.part(b, index)];
            let opcode = operation("==", of).unwrap_or(code::EQUAL);
            let numeric = Numeric::vector(Scalar::Bool, 1);
            let one = self.operate(opcode, numeric, &[&pair[0], &pair[1]]);
            all = Some(match all {
                Some(all) => self.operate(code::LOGICAL_AND, numeric, &[&all, &one]),
                None => one,
            });
        }
        Ok(all.unwrap_or(Operand {
            of: truth,
            held: Held::Nothing,
        }))
    }

    /// An operation with two sides on values.
    pub fn binary(
        &mut self,
        mark: &str,
        a: &Operand,
        b: &Operand,
        place: Place,
    ) -> Result<Operand> {
        let is_glsl = self.dialect == Dialect::Glsl;
        let single = Numeric::vector(Scalar::Bool, 1);
        let (Some(x), Some(y)) = (a.of.numeric(), b.of.numeric()) else {
            return match mark {
                "==" => self.same(a, b, place),
                "!=" => {
                    let same = self.same(a, b, place)?;
                    Ok(self.operate(code::LOGICAL_NOT, single, &[&same]))
                }
                _ => fault(place, alloc::format!("'{mark}' needs numbers")),
            };
        };
        if let "&&" | "||" | "^^" = mark {
            if is_glsl && (x != single || y != single) {
                return fault(place, alloc::format!("'{mark}' needs truth values"));
            }
            let (a, b) = (self.recast(a, Scalar::Bool), self.recast(b, Scalar::Bool));
            let (a, b) = self.alike(&a, &b, place)?;
            let opcode = match mark {
                "&&" => code::LOGICAL_AND,
                "||" => code::LOGICAL_OR,
                _ => code::LOGICAL_NOT_EQUAL,
            };
            return Ok(self.operate(opcode, a.numeric(), &[&a, &b]));
        }
        let is_product = x.shape != Shape::Scalar && y.shape != Shape::Scalar;
        if is_glsl && mark == "*" && is_product && (x.is_matrix() || y.is_matrix()) {
            return self.product(a, b, place);
        }
        if let "<<" | ">>" = mark {
            return self.shift(mark, a, b, place);
        }
        let (mut a, mut b) = self.alike(a, b, place)?;
        let mut of = a.numeric();
        if of.of == Scalar::Bool && !matches!(mark, "==" | "!=") {
            if is_glsl {
                return fault(place, alloc::format!("'{mark}' needs numbers"));
            }
            a = self.recast(&a, Scalar::Int);
            b = self.recast(&b, Scalar::Int);
            of = a.numeric();
        }
        let Some(opcode) = operation(mark, of.of) else {
            return fault(place, alloc::format!("'{mark}' needs integers"));
        };
        if !is_relation(mark) {
            return Ok(self.operate(opcode, of, &[&a, &b]));
        }
        let result = self.operate(opcode, of.with(Scalar::Bool), &[&a, &b]);
        if !is_glsl || of.count() == 1 {
            return Ok(result);
        }
        let opcode = match mark {
            "==" => code::ALL,
            "!=" => code::ANY,
            _ => return fault(place, alloc::format!("'{mark}' needs single numbers")),
        };
        Ok(self.emitted(opcode, Type::Numeric(single), &[result.id()]))
    }

    fn shift(&mut self, mark: &str, a: &Operand, b: &Operand, place: Place) -> Result<Operand> {
        let is_hlsl = self.dialect == Dialect::Hlsl;
        let mut a = a.clone();
        if is_hlsl && a.numeric().of == Scalar::Bool {
            a = self.recast(&a, Scalar::Int);
        }
        let (x, y) = (a.numeric(), b.numeric());
        let Some(shape) = self.common_shape(x.shape, y.shape) else {
            return fault(place, alloc::format!("the two sides of '{mark}' don't fit"));
        };
        let Some(opcode) = operation(mark, x.of).filter(|_| is_hlsl || y.of.is_integer()) else {
            return fault(place, alloc::format!("'{mark}' needs integers"));
        };
        let of = Numeric { of: x.of, shape };
        let a = self.cast(&a, &Type::Numeric(of), place)?;
        let amount = self.recast(b, Scalar::Uint);
        let amount = self.cast(&amount, &Type::Numeric(of.with(Scalar::Uint)), place)?;
        Ok(self.operate(opcode, of, &[&a, &amount]))
    }

    /// The product of matrices and vectors, each matrix `vectors` columns.
    pub fn product(&mut self, a: &Operand, b: &Operand, place: Place) -> Result<Operand> {
        let of = a.numeric().of.max(b.numeric().of);
        let (a, b) = (self.recast(a, of), self.recast(b, of));
        let wrong = || fault(place, "the two sides of a product don't fit");
        let (opcode, result) = match (a.numeric().shape, b.numeric().shape) {
            (Shape::Matrix { vectors, length }, Shape::Vector(count)) if vectors == count => {
                (145, Type::vector(of, length.into()))
            }
            (Shape::Vector(count), Shape::Matrix { vectors, length }) if length == count => {
                (144, Type::vector(of, vectors.into()))
            }
            (
                Shape::Matrix { vectors, length },
                Shape::Matrix {
                    vectors: columns,
                    length: rows,
                },
            ) if vectors == rows => (146, Type::matrix(of, columns, length)),
            _ => return wrong(),
        };
        Ok(self.emitted(opcode, result, &[a.id(), b.id()]))
    }

    fn assign(
        &mut self,
        operation: Option<&'static str>,
        target: &Expression,
        value: &Expression,
        place: Place,
    ) -> Result<Operand> {
        let to = self.expression(target)?;
        let given = self.expression(value)?;
        let is_object = to.of.has_objects() || matches!(to.held, Held::Nothing);
        if is_object && operation.is_none() {
            return match self.slot(target) {
                Some(slot) => {
                    slot.held = given.held.clone();
                    if slot.of == Type::Void {
                        slot.of = given.of.clone();
                    }
                    Ok(given)
                }
                None => fault(place, "a resource can't be written here"),
            };
        }
        let value = match operation {
            None => self.convert(&given, &to.of, place)?,
            Some(mark) => {
                let before = self.load(&to, place)?;
                let given = self.load(&given, place)?;
                let after = self.binary(mark, &before, &given, place)?;
                self.convert(&after, &to.of, place)?
            }
        };
        self.store(&to, &value, place)?;
        Ok(value)
    }

    /// The operand a name, or a member of what it names, stands for.
    fn slot(&mut self, expression: &Expression) -> Option<&mut Operand> {
        match &expression.kind {
            ExpressionKind::Name(name) => self.local_operand(name),
            ExpressionKind::Member(whole, name) => {
                let whole = self.slot(whole)?;
                let Type::Struct(of) = &whole.of else {
                    return None;
                };
                let index = of.members.iter().position(|member| member.name == *name)?;
                match &mut whole.held {
                    Held::Parts(parts) => parts.get_mut(index),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}
