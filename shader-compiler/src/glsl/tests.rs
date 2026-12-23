use super::{LinkOptions, Options, Program, UniformPlace, check, link};
use crate::check;
use crate::evaluate::compute_words;
use crate::ir::{Shader, Stage, Topology, slot};
use std::collections::BTreeSet;

const BUFFERS: &str = "#version 430\n\
    layout(local_size_x = 1) in;\n\
    layout(std430, binding = 0) buffer Given { uint given[]; };\n\
    layout(std430, binding = 1) buffer Taken { uint taken[]; };\n";

fn linked(sources: &[(Stage, &str)], options: &LinkOptions<'_>) -> Result<Program, String> {
    let units: Vec<_> = sources
        .iter()
        .map(|&(stage, source)| check(source, stage, &Options::default()).unwrap())
        .collect();
    let program = link(&units.iter().collect::<Vec<_>>(), options)?;
    for shader in &program.shaders {
        assert_eq!(check::check(shader), Ok(()));
    }
    Ok(program)
}

fn computed(source: &str, given: &[u32], count: usize) -> Vec<u32> {
    let program = linked(&[(Stage::Compute, source)], &LinkOptions::default()).unwrap();
    compute_words(&program.shaders[0], given, count)
}

#[test]
fn functions_loops_and_switches_run() {
    let source = format!(
        "{BUFFERS}
        uint sum(uint[4] values) {{
            uint total = 0u;
            for (int i = 0; i < 4; ++i) {{
                if (values[i] == 7u) continue;
                if (values[i] == 9u) break;
                total += values[i];
            }}
            return total;
        }}
        void halve(inout uint whole, out uint rest) {{ rest = whole & 1u; whole >>= 1; }}
        void main() {{
            uint all[4] = uint[4](given[0], given[1], given[2], given[3]);
            taken[0] = sum(all);
            uint whole = given[0];
            uint rest;
            halve(whole, rest);
            taken[1] = whole;
            taken[2] = rest;
            int steps = 0;
            do {{ steps += 3; }} while (steps < 10);
            taken[3] = uint(steps);
            switch (int(given[1])) {{
                case 7: taken[4] = 1u;
                case 8: taken[5] = 2u; break;
                default: taken[4] = 9u;
            }}
        }}"
    );
    assert_eq!(computed(&source, &[5, 7, 3, 9], 6), [8, 2, 1, 12, 1, 2]);
    assert_eq!(computed(&source, &[5, 8, 3, 9], 6), [16, 2, 1, 12, 0, 2]);
    assert_eq!(computed(&source, &[4, 0, 0, 0], 6), [4, 2, 0, 12, 9, 0]);
}

#[test]
fn matrices_are_columns() {
    let source = format!(
        "{BUFFERS}
        void main() {{
            float one = float(given[0]);
            mat2x3 m = mat2x3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0) * one;
            vec3 a = m * vec2(10.0, 1.0);
            vec2 b = vec3(1.0, 0.0, 1.0) * m;
            vec2 c = transpose(m)[2];
            uvec3 whole = uvec3(a);
            taken[0] = whole.x; taken[1] = whole.y; taken[2] = whole.z;
            taken[3] = uint(b.x); taken[4] = uint(b.y);
            taken[5] = uint(c.x); taken[6] = uint(c.y);
            taken[7] = uint(m[1].yx.y);
            a.zx = a.xy;
            whole = uvec3(a);
            taken[8] = whole.x; taken[9] = whole.y; taken[10] = whole.z;
        }}"
    );
    assert_eq!(
        computed(&source, &[1], 11),
        [14, 25, 36, 4, 10, 3, 6, 4, 25, 25, 14]
    );
}

#[test]
fn the_languages_own_functions_compute() {
    let source = format!(
        "{BUFFERS}
        void main() {{
            uint bits = given[0];
            taken[0] = bitfieldExtract(bits, 4, 8);
            taken[1] = uint(bitCount(bits));
            taken[2] = uint(findMSB(bits));
            taken[3] = uint(findLSB(bits));
            taken[4] = bitfieldReverse(given[1]);
            uint carry;
            taken[5] = uaddCarry(0xffffffffu, given[1] + 1u, carry);
            taken[6] = carry;
            uint high, low;
            umulExtended(given[1] << 16, 0x10000u, high, low);
            taken[7] = high;
            taken[8] = low;
            taken[9] = floatBitsToUint(unpackHalf2x16(given[1] * 0x3c004000u).x);
            taken[10] = uint(mod(-float(given[1]), 4.0));
            taken[11] = uint(mix(1.0, 3.0, 0.5 * float(given[1])));
            taken[12] = uint(all(lessThan(uvec2(given[1], 2u), uvec2(3u))));
        }}"
    );
    assert_eq!(
        computed(&source, &[0xf0f0, 1], 13),
        [
            0x0f,
            8,
            15,
            4,
            0x8000_0000,
            1,
            1,
            1,
            0,
            0x4000_0000,
            3,
            2,
            1
        ]
    );
}

#[test]
fn a_struct_in_a_buffer_lies_by_its_rule() {
    let source = "#version 430
        layout(local_size_x = 1) in;
        struct Part { vec3 place; float size; };
        layout(std430, binding = 0) buffer Given { uint count; Part parts[]; };
        layout(std430, binding = 1) buffer Taken { uint taken[]; };
        void main() {
            taken[0] = uint(parts.length());
            taken[1] = uint(parts[count - 1u].place.y);
            taken[2] = uint(parts[0].size);
        }";
    let mut given = vec![2, 0, 0, 0];
    given.extend((1..=8u8).map(|number| f32::from(number).to_bits()));
    assert_eq!(computed(source, &given, 3), [2, 6, 4]);
}

const VERTEX: &str = "#version 330
    uniform mat4 transform;
    uniform float unused;
    uniform vec3 colours[2];
    in vec3 position;
    in vec2 place;
    out vec2 at;
    out vec3 colour;
    out float lost;
    void main() {
        gl_Position = transform * vec4(position, 1.0);
        at = place;
        colour = colours[0];
        lost = 1.0;
    }";
const FRAGMENT: &str = "#version 330
    uniform vec3 colours[2];
    uniform sampler2D picture;
    in vec2 at;
    in vec3 colour;
    out vec4 result;
    void main() { result = vec4(colour * colours[1], 1.0) * texture(picture, at); }";

fn cells(varyings: &[crate::ir::Varying]) -> BTreeSet<(crate::ir::Slot, u8)> {
    varyings
        .iter()
        .filter(|varying| varying.slot < slot::POSITION)
        .flat_map(|varying| {
            (0..4)
                .filter(|component| varying.components & 1 << component != 0)
                .map(|component| (varying.slot, component))
        })
        .collect()
}

fn stages(program: &Program) -> [&Shader; 2] {
    [&program.shaders[0], &program.shaders[1]]
}

#[test]
fn what_two_stages_share_is_in_one_place() {
    let options = LinkOptions {
        attributes: &[("place", 3)],
        ..LinkOptions::default()
    };
    let sources = [(Stage::Fragment, FRAGMENT), (Stage::Vertex, VERTEX)];
    let program = linked(&sources, &options).unwrap();
    let [vertex, fragment] = stages(&program);
    assert_eq!(vertex.stage, Stage::Vertex);
    assert_eq!(cells(&vertex.outputs), cells(&fragment.inputs));
    assert_eq!(cells(&vertex.outputs).len(), 5);
    let uniform = |name: &str| program.uniforms.iter().find(|uniform| uniform.name == name);
    assert!(uniform("transform").is_some());
    assert!(uniform("unused").is_none());
    let colours = uniform("colours[0]").unwrap();
    assert_eq!(colours.length, Some(2));
    assert_eq!(colours.stages.count_ones(), 2);
    let UniformPlace::Default(at) = colours.place else {
        panic!("a uniform outside blocks is in the default one");
    };
    assert_eq!((at.offset % 16, at.array_stride), (0, 16));
    assert!(matches!(
        uniform("picture").unwrap().place,
        UniformPlace::Binding {
            binding: 0,
            first: 0,
            ..
        }
    ));
    let place = program.attributes.iter().find(|own| own.name == "place");
    assert_eq!(place.unwrap().location, 3);
    assert_eq!(program.outputs.len(), 1);
    assert_eq!(program.outputs[0].location, 0);
}

#[test]
fn stages_that_disagree_are_refused() {
    let link_with = |fragment: &str| {
        let sources = [(Stage::Vertex, VERTEX), (Stage::Fragment, fragment)];
        linked(&sources, &LinkOptions::default()).unwrap_err()
    };
    let other = FRAGMENT.replace("in vec3 colour", "in vec4 colour");
    let other = other.replace("(colour *", "(colour.xyz *");
    assert!(link_with(&other).contains("isn't the same"));
    let missing = FRAGMENT.replace("in vec2 at", "in vec2 elsewhere");
    let missing = missing.replace("picture, at", "picture, elsewhere");
    assert!(link_with(&missing).contains("nothing before"));
}

#[test]
fn captured_outputs_follow_each_other() {
    let options = LinkOptions {
        captures: &["at", "colour"],
        ..LinkOptions::default()
    };
    let program = linked(&[(Stage::Vertex, VERTEX)], &options).unwrap();
    let shader = &program.shaders[0];
    assert_eq!(shader.capture_strides, [20, 0, 0, 0]);
    let components: u32 = shader
        .captures
        .iter()
        .map(|capture| u32::from(capture.components))
        .sum();
    assert_eq!(components, 5);
    assert_eq!(program.captured[1].offset, 8);
    let options = LinkOptions {
        captures: &["nothing"],
        ..options
    };
    assert!(linked(&[(Stage::Vertex, VERTEX)], &options).is_err());
}

#[test]
fn the_fixed_pipelines_names_are_known() {
    let vertex = "varying vec2 at;
        void main() {
            gl_Position = ftransform();
            gl_FrontColor = gl_Color;
            at = gl_MultiTexCoord0.xy;
        }";
    let fragment = "uniform sampler2D picture;
        varying vec2 at;
        void main() { gl_FragColor = texture2D(picture, at) * gl_Color; }";
    let options = LinkOptions {
        colour_count: 1,
        ..LinkOptions::default()
    };
    let sources = [(Stage::Vertex, vertex), (Stage::Fragment, fragment)];
    let program = linked(&sources, &options).unwrap();
    let is_there = |name: &str| program.uniforms.iter().any(|uniform| uniform.name == name);
    assert!(is_there("gl_ModelViewProjectionMatrix"));
    assert!(is_there("picture"));
    let [_, fragment] = stages(&program);
    assert!(fragment.outputs.iter().any(|output| output.slot == 0));
}

#[test]
fn a_geometry_shader_reads_every_vertex() {
    let vertex = "#version 330
        in vec2 place;
        out Data { vec2 at; } given;
        void main() { given.at = place; gl_Position = vec4(place, 0.0, 1.0); }";
    let geometry = "#version 330
        layout(triangles) in;
        layout(triangle_strip, max_vertices = 3) out;
        in Data { vec2 at; } given[];
        out vec2 at;
        void main() {
            for (int i = 0; i < given.length(); ++i) {
                gl_Position = gl_in[i].gl_Position;
                at = given[i].at;
                EmitVertex();
            }
            EndPrimitive();
        }";
    let fragment = "#version 330
        in vec2 at;
        out vec4 result;
        void main() { result = at.xyxy; }";
    let sources = [
        (Stage::Vertex, vertex),
        (Stage::Geometry, geometry),
        (Stage::Fragment, fragment),
    ];
    let program = linked(&sources, &LinkOptions::default()).unwrap();
    let execution = &program.shaders[1].execution;
    assert_eq!(execution.vertices, 3);
    assert_eq!(execution.input, Topology::Triangles);
    assert_eq!(execution.output, Topology::TriangleStrip);
    assert_eq!(
        cells(&program.shaders[1].outputs),
        cells(&program.shaders[2].inputs)
    );
}

#[test]
fn a_fault_names_its_line() {
    for body in ["int a = 1 +;", "int a = vec2(1.0);", "missing = 1.0;"] {
        let source = format!("#version 330\nvoid main() {{\n{body}\n}}");
        let faults = check(&source, Stage::Vertex, &Options::default()).unwrap_err();
        assert_eq!(faults[0].place.line, 3, "{body}");
    }
}

#[test]
fn half_a_source_is_refused_and_never_a_panic() {
    for source in [VERTEX, FRAGMENT] {
        for length in 0..source.len() {
            let _ = check(&source[..length], Stage::Vertex, &Options::default());
        }
    }
    let deep = format!("void main() {{ float a = {}", "(".repeat(1 << 16));
    assert!(check(&deep, Stage::Vertex, &Options::default()).is_err());
}
