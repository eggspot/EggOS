//! Where a fragment's colours go, and what they are mixed with there: these GPUs leave that to
//! the shader.

use super::instruction::MemoryFormat;
use super::prepare::{Prepared, own};
use super::{UserData, outputs::effect};
use crate::builder::Builder;
use crate::formulas::{from_normalised, to_normalised};
use crate::ir::{Alu, Value, Width};
use crate::passes::hardware::ask;
use alloc::vec::Vec;

/// What a colour, its own or the target's, is multiplied by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlendFactor {
    Zero,
    One,
    SourceColour,
    OneMinusSourceColour,
    TargetColour,
    OneMinusTargetColour,
    SourceAlpha,
    OneMinusSourceAlpha,
    TargetAlpha,
    OneMinusTargetAlpha,
    ConstantColour,
    OneMinusConstantColour,
    ConstantAlpha,
    OneMinusConstantAlpha,
    /// The lesser of the source's alpha and what the target's leaves of one; one for the alpha.
    SourceAlphaSaturated,
    SecondColour,
    OneMinusSecondColour,
    SecondAlpha,
    OneMinusSecondAlpha,
}

/// How the two are combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlendCombination {
    Add,
    Subtract,
    /// The target less the source.
    ReverseSubtract,
    /// The lesser, without factors.
    Least,
    Greatest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlendEquation {
    pub combination: BlendCombination,
    pub source: BlendFactor,
    pub target: BlendFactor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Blend {
    pub colour: BlendEquation,
    pub alpha: BlendEquation,
}

/// What two bits, the source's and the target's, give: a bit for each case, from neither set,
/// the target's alone and the source's alone to both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LogicOperation(pub u8);

/// What the numbers of a target mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetNumbers {
    Float,
    /// From zero, or from minus one, to one, with so many bits each.
    Normalised {
        is_signed: bool,
        bits: u8,
    },
    /// Whole numbers with so many bits each, which larger ones are kept within.
    Whole {
        is_signed: bool,
        bits: [u8; 4],
    },
}

/// Where a colour goes in the tile's memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Target {
    pub format: MemoryFormat,
    pub numbers: TargetNumbers,
    pub components: u8,
    /// The byte of a sample's memory it starts at.
    pub offset: u16,
    /// A bit for each component that is written.
    pub mask: u8,
    pub blend: Option<Blend>,
    pub logic: Option<LogicOperation>,
}

impl Target {
    /// Whether the hardware can leave some components as they are.
    const fn has_parts(&self) -> bool {
        !matches!(
            self.format,
            MemoryFormat::Rgb10A2 | MemoryFormat::Rg11B10Float | MemoryFormat::Rgb9E5
        )
    }

    const fn all(&self) -> u8 {
        (1 << self.components) - 1
    }

    /// Whether its numbers are moved in halves of registers.
    pub(super) const fn is_of_halves(&self) -> bool {
        matches!(self.format, MemoryFormat::Whole8 | MemoryFormat::Whole16)
    }
}

const COMPONENTS: usize = 4;
const ALPHA: usize = 3;

/// The numbers a target has, as floats or whole ones, and one for an alpha that isn't there.
fn stored(builder: &mut Builder, place: u8, target: &Target) -> Vec<Value> {
    (0..COMPONENTS as u8)
        .map(|component| {
            if component >= target.components {
                let is_alpha = usize::from(component) == ALPHA;
                return builder.float(f64::from(u8::from(is_alpha)), Width::W32);
            }
            let detail = u32::from(place) << 2 | u32::from(component);
            let word = ask(builder, own::LOAD_TILE, detail, &[], true, Width::W32);
            match (target.format, target.numbers) {
                (MemoryFormat::Float16, _) => {
                    let half = builder.alu_to(Alu::UToU, &[word], Width::W16);
                    let float = builder.alu_to(Alu::FToF, &[half], Width::W32);
                    kept_within(builder, target, component, float)
                }
                (
                    MemoryFormat::Whole8 | MemoryFormat::Whole16,
                    TargetNumbers::Whole {
                        is_signed: true, ..
                    },
                ) => {
                    let width = match target.format {
                        MemoryFormat::Whole8 => Width::W8,
                        _ => Width::W16,
                    };
                    let small = builder.alu_to(Alu::UToU, &[word], width);
                    builder.alu_to(Alu::SToS, &[small], Width::W32)
                }
                _ => word,
            }
        })
        .collect()
}

/// A number no greater and no less than the target can have.
fn kept_within(builder: &mut Builder, target: &Target, component: u8, value: Value) -> Value {
    match target.numbers {
        TargetNumbers::Float => value,
        TargetNumbers::Normalised {
            is_signed: false, ..
        } => builder.alu(Alu::FSaturate, &[value]),
        TargetNumbers::Normalised { .. } => {
            let [least, most] = [-1.0, 1.0].map(|limit| builder.float(limit, Width::W32));
            builder.fclamp(value, least, most)
        }
        TargetNumbers::Whole { is_signed, bits } => {
            let bits = u32::from(bits[usize::from(component)]);
            if bits == 0 || bits >= u32::BITS {
                return value;
            }
            if !is_signed {
                let most = builder.integer((1 << bits) - 1);
                return builder.alu(Alu::UMin, &[value, most]);
            }
            let most = (1u32 << (bits - 1)) - 1;
            let [least, most] = [!most, most].map(|limit| builder.integer(limit));
            let value = builder.alu(Alu::SMin, &[value, most]);
            builder.alu(Alu::SMax, &[value, least])
        }
    }
}

/// What a colour is mixed from.
struct Mixer<'a> {
    source: &'a [Value],
    second: &'a [Value],
    target: &'a [Value],
}

impl Mixer<'_> {
    fn factor(
        &self,
        builder: &mut Builder,
        prepared: &mut Prepared,
        factor: BlendFactor,
        component: usize,
    ) -> Value {
        let mut constant = |builder: &mut Builder, component: usize| {
            let data = UserData::BlendConstant(component as u8);
            prepared.user(builder, data)
        };
        let (value, is_rest) = match factor {
            BlendFactor::Zero => return builder.float(0.0, Width::W32),
            BlendFactor::One => return builder.float(1.0, Width::W32),
            BlendFactor::SourceColour => (self.source[component], false),
            BlendFactor::OneMinusSourceColour => (self.source[component], true),
            BlendFactor::TargetColour => (self.target[component], false),
            BlendFactor::OneMinusTargetColour => (self.target[component], true),
            BlendFactor::SourceAlpha => (self.source[ALPHA], false),
            BlendFactor::OneMinusSourceAlpha => (self.source[ALPHA], true),
            BlendFactor::TargetAlpha => (self.target[ALPHA], false),
            BlendFactor::OneMinusTargetAlpha => (self.target[ALPHA], true),
            BlendFactor::ConstantColour => (constant(builder, component), false),
            BlendFactor::OneMinusConstantColour => (constant(builder, component), true),
            BlendFactor::ConstantAlpha => (constant(builder, ALPHA), false),
            BlendFactor::OneMinusConstantAlpha => (constant(builder, ALPHA), true),
            BlendFactor::SecondColour => (self.second[component], false),
            BlendFactor::OneMinusSecondColour => (self.second[component], true),
            BlendFactor::SecondAlpha => (self.second[ALPHA], false),
            BlendFactor::OneMinusSecondAlpha => (self.second[ALPHA], true),
            BlendFactor::SourceAlphaSaturated => {
                let one = builder.float(1.0, Width::W32);
                if component == ALPHA {
                    return one;
                }
                let left = builder.fsub(one, self.target[ALPHA]);
                return builder.alu(Alu::FMin, &[self.source[ALPHA], left]);
            }
        };
        match is_rest {
            true => {
                let one = builder.float(1.0, Width::W32);
                builder.fsub(one, value)
            }
            false => value,
        }
    }

    fn mixed(
        &self,
        builder: &mut Builder,
        prepared: &mut Prepared,
        blend: Blend,
        component: usize,
    ) -> Value {
        let equation = match component {
            ALPHA => blend.alpha,
            _ => blend.colour,
        };
        let (source, target) = (self.source[component], self.target[component]);
        match equation.combination {
            BlendCombination::Least => return builder.alu(Alu::FMin, &[source, target]),
            BlendCombination::Greatest => return builder.alu(Alu::FMax, &[source, target]),
            _ => {}
        }
        let of_source = self.factor(builder, prepared, equation.source, component);
        let of_target = self.factor(builder, prepared, equation.target, component);
        let source = builder.fmul(source, of_source);
        let target = builder.fmul(target, of_target);
        match equation.combination {
            BlendCombination::Subtract => builder.fsub(source, target),
            BlendCombination::ReverseSubtract => builder.fsub(target, source),
            _ => builder.fadd(source, target),
        }
    }
}

/// The bits of two numbers combined.
fn combined(
    builder: &mut Builder,
    operation: LogicOperation,
    numbers: TargetNumbers,
    [source, target]: [Value; 2],
) -> Value {
    let (bits, is_signed) = match numbers {
        TargetNumbers::Float => return source,
        TargetNumbers::Normalised { is_signed, bits } => (Some(u32::from(bits)), is_signed),
        TargetNumbers::Whole { .. } => (None, false),
    };
    let [source, target] = [source, target].map(|value| match bits {
        Some(bits) => to_normalised(builder, value, bits, is_signed),
        None => value,
    });
    let not = |builder: &mut Builder, value: Value| builder.alu(Alu::Not, &[value]);
    let mut result = builder.integer(0);
    for (case, are_set) in [[false, false], [false, true], [true, false], [true, true]]
        .into_iter()
        .enumerate()
    {
        if operation.0 >> case & 1 == 0 {
            continue;
        }
        let source = if are_set[0] {
            source
        } else {
            not(builder, source)
        };
        let target = if are_set[1] {
            target
        } else {
            not(builder, target)
        };
        let both = builder.alu(Alu::And, &[source, target]);
        result = builder.alu(Alu::Or, &[result, both]);
    }
    match bits {
        Some(bits) => {
            let mask = builder.integer(u32::MAX >> (u32::BITS - bits.clamp(1, u32::BITS)));
            let number = builder.alu(Alu::And, &[result, mask]);
            from_normalised(builder, number, 0, bits, is_signed)
        }
        None => result,
    }
}

/// Writes a colour to target number `place`, mixed with what is there.
pub(super) fn write_colour(
    builder: &mut Builder,
    prepared: &mut Prepared,
    (place, target): (u8, &Target),
    (source, second): (&[Value], &[Value]),
    samples: Value,
) {
    let written = target.mask & target.all();
    if written == 0 {
        return;
    }
    let keeps_some = written != target.all() && !target.has_parts();
    let is_whole = matches!(target.numbers, TargetNumbers::Whole { .. });
    let blend = target.blend.filter(|_| target.logic.is_none() && !is_whole);
    let needs_target = keeps_some || blend.is_some() || target.logic.is_some();
    let kept: Vec<Value> = match needs_target {
        true => {
            prepared.reads_tile = true;
            stored(builder, place, target)
        }
        false => Vec::new(),
    };
    let source: Vec<Value> = (0..)
        .zip(source)
        .map(
            |(component, &value)| match component < target.components || !is_whole {
                true => kept_within(builder, target, component, value),
                false => value,
            },
        )
        .collect();
    let mixer = Mixer {
        source: &source,
        second,
        target: &kept,
    };
    let mut colour = Vec::with_capacity(target.components.into());
    for component in 0..usize::from(target.components) {
        let is_written = written >> component & 1 != 0;
        if !is_written && keeps_some {
            colour.push(kept[component]);
        } else if is_written {
            let own = source[component];
            colour.push(match (blend, target.logic) {
                (Some(blend), _) => mixer.mixed(builder, prepared, blend, component),
                (None, Some(logic)) => {
                    combined(builder, logic, target.numbers, [own, kept[component]])
                }
                (None, None) => own,
            });
        }
    }
    let mask = if keeps_some { target.all() } else { written };
    prepared.reads_tile |= mask != target.all();
    if target.is_of_halves() {
        colour = in_halves(builder, &colour);
    }
    let mut arguments = alloc::vec![samples];
    arguments.extend(colour);
    let detail = u32::from(place) << 8 | u32::from(mask);
    effect(builder, own::STORE_TILE, detail, &arguments);
}

/// Numbers two in a word each.
fn in_halves(builder: &mut Builder, numbers: &[Value]) -> Vec<Value> {
    const HALF: u32 = 16;
    numbers
        .chunks(2)
        .map(|numbers| crate::formulas::pack(builder, numbers, HALF))
        .collect()
}
