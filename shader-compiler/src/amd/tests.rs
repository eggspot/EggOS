//! Compares what the chosen instructions compute with what the shader means, on every
//! generation, and the encoder with words the hardware is known to take.

mod wave;

use super::encode::words_of;
use super::instruction::{AmdInstruction, Details, NULL, Operand, SCALAR, VCC, VCC_LOW, VECTOR};
use super::opcodes::{Format, Opcode};
use super::*;
use crate::builder::Builder;
use crate::evaluate::read_word;
use crate::machine::Step;
use crate::machine::cases::{
    self, CONSTANTS_AT, Case, Flat, HIGH, PUSH_CONSTANTS_AT, TABLE_AT, drawing_shaders, shader_of,
    sum_up_to,
};
use wave::Wave;

const GENERATIONS: [Generation; 6] = [
    Generation::Gfx9,
    Generation::Gfx10,
    Generation::Gfx10_3,
    Generation::Gfx11,
    Generation::Gfx11_5,
    Generation::Gfx12,
];

/// The memory after the instructions for `shader` have run on `flat`, and the program.
fn run_as_wave(
    shader: &Shader,
    generation: Generation,
    mut flat: Flat,
) -> (Flat, Program<AmdInstruction>) {
    let options = AmdOptions {
        address_high: HIGH,
        ..AmdOptions::new(generation)
    };
    let Chosen {
        program,
        constants,
        compiled,
    } = choose(shader, &options).unwrap();
    flat.put_constants(&constants);
    let push_constants = flat.push_constants();
    let mut wave = Wave::new(
        generation,
        &mut flat.0,
        compiled.scratch_bytes,
        compiled.shared_bytes,
    );
    wave.memory_high = HIGH;
    wave.constants_at = CONSTANTS_AT;
    for (at, data) in (0..).zip(&compiled.user_data) {
        let word = match *data {
            UserData::Table(0) => TABLE_AT,
            UserData::PushConstants => PUSH_CONSTANTS_AT,
            UserData::PushConstant(index) => push_constants[index as usize],
            UserData::ScratchLow | UserData::ScratchHigh => 0,
            other => panic!("a compute shader asks for {other:?}"),
        };
        wave.set_scalar(at, word);
    }
    for lane in 0..generation.lanes() {
        wave.set_vector(0, lane as usize, lane);
        if generation < Generation::Gfx11 {
            wave.set_vector(1, lane as usize, 0);
            wave.set_vector(2, lane as usize, 0);
        }
    }
    wave.run(&program);
    (flat, program)
}

/// Has every generation's instructions run `case`, and gives back the programs.
fn agree(case: &Case) -> Vec<Program<AmdInstruction>> {
    let mut programs = Vec::new();
    for generation in GENERATIONS {
        case.agree(generation.lanes(), &generation, &mut |shader, flat| {
            let (flat, program) = run_as_wave(shader, generation, flat);
            compile(shader, &AmdOptions::new(generation)).unwrap();
            programs.push(program);
            flat
        });
    }
    programs
}

fn counts(program: &Program<AmdInstruction>, is_wanted: impl Fn(&AmdInstruction) -> bool) -> usize {
    program
        .blocks
        .iter()
        .flat_map(|block| &block.steps)
        .filter(|step| matches!(step, Step::Own(own) if is_wanted(own)))
        .count()
}

#[test]
fn integer_arithmetic_agrees_by_lane_and_shared() {
    agree(&cases::integer_arithmetic());
}

#[test]
fn wide_integers_agree() {
    agree(&cases::wide_integers());
}

#[test]
fn small_integers_ignore_the_bits_above_them() {
    agree(&cases::small_integers());
}

#[test]
fn floats_agree_where_the_result_is_exact() {
    agree(&cases::exact_floats());
}

#[test]
fn lanes_go_their_own_ways() {
    agree(&cases::parting_lanes());
}

#[test]
fn a_branch_all_lanes_take_together_is_a_jump() {
    let programs = agree(&cases::shared_branch());
    for program in programs {
        let jumps = counts(&program, |own| {
            matches!(own.opcode, Opcode::SCbranchScc0 | Opcode::SCbranchScc1)
        });
        assert_eq!(jumps, 1);
        let changes = counts(&program, |own| own.opcode.changes_lanes());
        assert_eq!(changes, 0);
    }
}

#[test]
fn subgroups_combine_and_share() {
    agree(&cases::subgroups());
}

#[test]
fn more_values_than_registers_are_stored_and_loaded() {
    let programs = agree(&cases::many_values());
    for program in programs {
        assert!(counts(&program, |own| own.opcode.format() == Format::Scratch) > 0);
    }
}

#[test]
fn shared_values_that_do_not_fit_go_to_lanes_of_vectors() {
    agree(&cases::many_shared_values());
}

#[test]
fn arrays_and_push_constants_are_found() {
    let programs = agree(&cases::arrays_and_push_constants());
    for program in programs {
        assert_eq!(counts(&program, |own| own.opcode == Opcode::SGetpcB64), 1);
    }
}

#[test]
fn shared_memory_is_written_read_and_combined() {
    agree(&cases::shared_memory());
}

fn register(file: u8, at: u16, size: u8) -> Operand {
    Operand::Register(Register::fixed(file, at, size))
}

#[test]
fn words_are_those_the_hardware_takes() {
    let scalar = |at, size| Register::fixed(SCALAR, at, size);
    let vector = |at, size| Register::fixed(VECTOR, at, size);
    let v = |at| register(VECTOR, at, 1);
    let s = |at, size| register(SCALAR, at, size);
    let load = AmdInstruction {
        details: Details::number(16),
        ..AmdInstruction::new(Opcode::SLoadDword, Some(scalar(0, 1)), &[s(2, 2)])
    };
    let global = AmdInstruction {
        details: Details::number(8),
        ..AmdInstruction::new(
            Opcode::GlobalLoadDword,
            Some(vector(1, 1)),
            &[v(0), s(2, 2), Operand::None],
        )
    };
    let shared = AmdInstruction::new(Opcode::DsWriteB32, None, &[v(0), v(1)]);
    let export = AmdInstruction {
        details: Details {
            components: 15,
            is_last: true,
            is_updated: true,
            ..Details::NONE
        },
        ..AmdInstruction::new(Opcode::Exp, None, &[v(0), v(1), v(2), v(3)])
    };
    let compare = |generation: Generation| AmdInstruction {
        mask: Some(match generation.lanes() {
            64 => VCC,
            _ => VCC_LOW,
        }),
        ..AmdInstruction::new(Opcode::VCmpLtU32, None, &[v(1), v(2)])
    };
    let new = AmdInstruction::new;
    let moved = new(Opcode::SMovB32, Some(scalar(0, 1)), &[s(1, 1)]);
    let sum = new(Opcode::SAddU32, Some(scalar(0, 1)), &[s(1, 1), s(2, 1)]);
    let copied = new(Opcode::VMovB32, Some(vector(1, 1)), &[v(2)]);
    let added = new(Opcode::VAddF32, Some(vector(0, 1)), &[v(1), v(2)]);
    let fused = new(Opcode::VFmaF32, Some(vector(0, 1)), &[v(1), v(2), v(3)]);
    let end = new(Opcode::SEndpgm, None, &[]);
    let known: [(&AmdInstruction, [&[u32]; 4]); 10] = [
        (
            &moved,
            [
                &[0xBE80_0001],
                &[0xBE80_0301],
                &[0xBE80_0001],
                &[0xBE80_0001],
            ],
        ),
        (&sum, [&[0x8000_0201]; 4]),
        (&copied, [&[0x7E02_0302]; 4]),
        (
            &added,
            [
                &[0x0200_0501],
                &[0x0600_0501],
                &[0x0600_0501],
                &[0x0600_0501],
            ],
        ),
        (
            &fused,
            [
                &[0xD1CB_0000, 0x040E_0501],
                &[0xD54B_0000, 0x040E_0501],
                &[0xD613_0000, 0x040E_0501],
                &[0xD613_0000, 0x040E_0501],
            ],
        ),
        (
            &end,
            [
                &[0xBF81_0000],
                &[0xBF81_0000],
                &[0xBFB0_0000],
                &[0xBFB0_0000],
            ],
        ),
        (
            &load,
            [
                &[0xC002_0001, 0x0000_0010],
                &[0xF400_0001, 0xFA00_0010],
                &[0xF400_0001, 0xF800_0010],
                &[0xF400_0001, 0xF800_0010],
            ],
        ),
        (
            &global,
            [
                &[0xDC50_8008, 0x0102_0000],
                &[0xDC30_8008, 0x0102_0000],
                &[0xDC52_0008, 0x0102_0000],
                &[0xEE05_0002, 0x0000_0001, 0x0000_0800],
            ],
        ),
        (
            &shared,
            [
                &[0xD81A_0000, 0x0000_0100],
                &[0xD834_0000, 0x0000_0100],
                &[0xD834_0000, 0x0000_0100],
                &[0xD834_0000, 0x0000_0100],
            ],
        ),
        (
            &export,
            [
                &[0xC400_180F, 0x0302_0100],
                &[0xF800_180F, 0x0302_0100],
                &[0xF800_080F, 0x0302_0100],
                &[0xF800_080F, 0x0302_0100],
            ],
        ),
    ];
    let kinds = [
        Generation::Gfx9,
        Generation::Gfx10,
        Generation::Gfx11,
        Generation::Gfx12,
    ];
    for (own, expected) in known {
        for (generation, words) in kinds.into_iter().zip(expected) {
            assert_eq!(
                words_of(own, generation).unwrap(),
                words,
                "{:?} on {generation:?}",
                own.opcode
            );
        }
    }
    let compared = [0x7D92_0501, 0x7D82_0501, 0x7C92_0501, 0x7C92_0501];
    for (generation, word) in kinds.into_iter().zip(compared) {
        assert_eq!(words_of(&compare(generation), generation).unwrap(), [word]);
    }
    assert_eq!(Operand::from(NULL).register(), Some(NULL));
}

#[test]
fn drawing_shaders_export_what_the_next_stage_takes() {
    let (vertex, fragment) = drawing_shaders();
    for generation in GENERATIONS {
        let attributes = [0, 1].map(|slot| Attribute {
            slot,
            rate: Rate::Vertex,
        });
        let mut options = AmdOptions {
            attributes: &attributes,
            passed: &[0],
            ..AmdOptions::new(generation)
        };
        let Chosen {
            program, compiled, ..
        } = choose(&vertex, &options).unwrap();
        assert!(compiled.user_data.contains(&UserData::Attributes));
        let StageFacts::Vertex(facts) = compiled.stage else {
            panic!("a vertex shader has a vertex shader's facts");
        };
        assert_eq!(facts.positions, 1);
        assert!(!facts.has_primitive_number);
        let is_ring = generation >= Generation::Gfx11;
        assert_eq!(
            compiled.user_data.contains(&UserData::AttributeRing),
            is_ring
        );
        let exports = counts(&program, |own| own.opcode == Opcode::Exp);
        assert_eq!(exports, 2, "{generation:?}");
        options.colours[0] = ColourExport::Half;
        let Chosen {
            program, compiled, ..
        } = choose(&fragment, &options).unwrap();
        let StageFacts::Fragment(facts) = compiled.stage else {
            panic!("a fragment shader has a fragment shader's facts");
        };
        assert!(facts.gives_up);
        assert!(!facts.has_depth);
        assert_eq!(facts.passed.len(), 1);
        assert_ne!(facts.inputs, 0);
        let last = counts(&program, |own| {
            own.opcode == Opcode::Exp && own.details.is_last
        });
        assert!(last >= 1);
        for shader in [&vertex, &fragment] {
            let compiled = compile(shader, &options).unwrap();
            let run = compiled.run_words as usize;
            assert!(run <= compiled.code.len());
            let end = words_of(&AmdInstruction::new(Opcode::SEndpgm, None, &[]), generation);
            assert!(compiled.code[..run].ends_with(&end.unwrap()));
        }
    }
}

#[test]
fn registers_stay_within_what_is_reported() {
    let shader = shader_of(32, &|builder, lane| vec![sum_up_to(builder, lane)]);
    for generation in GENERATIONS {
        let options = AmdOptions::new(generation);
        let Chosen {
            program, compiled, ..
        } = choose(&shader, &options).unwrap();
        for (file, at) in Wave::registers_of(&program) {
            let is_inside = match file {
                SCALAR => at < compiled.scalars || at >= generation.scalar_units(),
                VECTOR => at < compiled.vectors,
                _ => true,
            };
            assert!(is_inside, "register {at} of file {file} on {generation:?}");
        }
    }
}

#[test]
fn what_has_no_place_is_refused() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let word = read_word(&mut builder, 0);
    crate::evaluate::write_word(&mut builder, 0, word);
    let shader = builder.finish();
    let options = AmdOptions::new(Generation::Gfx10_3);
    assert_eq!(compile(&shader, &options), Err(CompileError::NoLayout));
    let geometry = Shader::new(Stage::Geometry);
    assert!(matches!(
        compile(&geometry, &options),
        Err(CompileError::Unsupported(_))
    ));
}
