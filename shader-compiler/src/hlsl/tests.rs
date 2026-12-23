use super::{Compiled, Options, RegisterSet, Source, Target, compile, preprocess};
use crate::check::check;
use crate::dxso::state::usage;
use crate::evaluate::compute_words;
use crate::ir::{BindingClass, Stage, Topology, slot};
use crate::source::preprocess::Request;

const VIEWS: &str = "RWByteAddressBuffer given : register(u0);\n\
    RWByteAddressBuffer taken : register(u1);\n";

fn source<'a>(text: &'a str, profile: &str) -> Source<'a> {
    Source {
        name: "test.hlsl",
        text,
        macros: &[],
        entry: "main",
        target: Target::read(profile).unwrap(),
        by_rows: false,
        is_compatible: false,
    }
}

fn compiled(text: &str, profile: &str) -> Compiled {
    let compiled = compile(&source(text, profile), None, &Options::default()).unwrap();
    assert_eq!(check(&compiled.shader), Ok(()));
    compiled
}

fn computed(body: &str, given: &[u32], count: usize) -> Vec<u32> {
    let text = format!("{VIEWS}{body}");
    compute_words(&compiled(&text, "cs_5_0").shader, given, count)
}

#[test]
fn profiles_are_read() {
    let target = Target::read("vs_4_0_level_9_3").unwrap();
    assert_eq!((target.stage, target.major), (Stage::Vertex, 4));
    assert!(Target::read("ps_2_a").unwrap().is_old());
    for unknown in ["hs_4_0", "ps_6_0", "fx_5_0", "gs_3_0", "ps", "ps_x_0"] {
        assert_eq!(Target::read(unknown), None, "{unknown}");
    }
}

#[test]
fn structs_functions_and_loops_run() {
    let body = "static const uint steps[3] = { 1, 10, 100 };
        struct Pair {
            uint a;
            float b;
            uint sum() { return a + (uint)b; }
        };
        void halve(inout uint whole, out uint rest) { rest = whole & 1; whole >>= 1; }
        [numthreads(1, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID) {
            uint total = id.x;
            [unroll] for (uint i = 0; i < 3; i++)
                total += given.Load(4 * i) * steps[i];
            taken.Store(0, total);
            Pair pair = { total, 2.5 };
            taken.Store(4, pair.sum());
            uint rest;
            halve(total, rest);
            taken.Store2(8, uint2(total, rest));
        }";
    assert_eq!(computed(body, &[5, 7, 3], 4), [375, 377, 187, 1]);
}

#[test]
fn matrices_are_rows() {
    let body = "[numthreads(1, 1, 1)]
        void main() {
            float one = given.Load(0);
            float2x3 m = float2x3(1, 2, 3, 4, 5, 6) * one;
            taken.Store2(0, (uint2)mul(m, float3(1, 0, 1)));
            taken.Store3(8, (uint3)mul(float2(10, 1), m));
            taken.Store4(20, (uint4)float4(m[1][2], m._m01, m._21, transpose(m)[2].y));
        }";
    assert_eq!(computed(body, &[1], 9), [4, 10, 14, 25, 36, 6, 2, 4, 6]);
}

#[test]
fn constants_and_resources_get_their_registers() {
    let text = "cbuffer Scene : register(b2) {
            float4x4 view; float3 eye; float time; float3 light; float2 size;
        };
        Texture2D picture;
        SamplerState filter;
        Texture2D second : register(t0);
        struct Input {
            float4 place : SV_Position;
            float2 at : TEXCOORD0;
            float fade : TEXCOORD1;
            nointerpolation uint kind : KIND;
        };
        float4 main(Input input) : SV_Target {
            float4 colour = picture.Sample(filter, input.at * size);
            colour += second.Sample(filter, input.at) * input.fade * time;
            return colour + mul(view, float4(eye + light, input.kind));
        }";
    let compiled = compiled(text, "ps_5_0");
    let [buffer] = &compiled.buffers[..] else {
        panic!("only what is used has a buffer");
    };
    assert_eq!((&*buffer.name, buffer.bytes), ("Scene", 112));
    let offsets: Vec<u32> = buffer.variables.iter().map(|own| own.offset).collect();
    assert_eq!(offsets, [0, 64, 76, 80, 96]);
    let place = |name: &str| {
        let bound = compiled.bindings.iter().find(|bound| &*bound.name == name);
        bound.map(|bound| (bound.class, bound.space, bound.register))
    };
    assert_eq!(place("second"), Some((BindingClass::Sampled, 0, 0)));
    assert_eq!(place("picture"), Some((BindingClass::Sampled, 0, 1)));
    assert_eq!(place("filter"), Some((BindingClass::Sampler, 0, 0)));
    assert_eq!(place("Scene"), Some((BindingClass::Uniform, 0, 2)));
    let inputs: Vec<_> = compiled
        .inputs
        .iter()
        .map(|own| (own.name.as_str(), own.index, own.register, own.mask))
        .collect();
    assert_eq!(
        inputs,
        [
            ("SV_POSITION", 0, 0, 0b1111),
            ("TEXCOORD", 0, 1, 0b0011),
            ("TEXCOORD", 1, 1, 0b0100),
            ("KIND", 0, 2, 0b0001),
        ]
    );
}

#[test]
fn a_plain_sampler_of_a_new_target_brings_its_texture() {
    let text = "sampler picture;
        float4 main(float2 at : TEXCOORD0) : SV_Target { return tex2D(picture, at); }";
    let compiled = compiled(text, "ps_4_0");
    assert_eq!(compiled.bindings.len(), 1);
    assert_eq!(compiled.bindings[0].class, BindingClass::Sampled);
}

#[test]
fn direct3d_9_keeps_constants_in_registers() {
    let pixel = "sampler2D picture : register(s1);
        float4 tint : register(c3);
        float4 main(float2 at : TEXCOORD0, float4 colour : COLOR0) : COLOR {
            return tex2D(picture, at) * tint * colour;
        }";
    let pixel = compiled(pixel, "ps_2_0");
    let constant = |name: &str| {
        let found = pixel.constants.iter().find(|own| &*own.name == name);
        found.map(|own| (own.set, own.register, own.count))
    };
    assert_eq!(constant("picture"), Some((RegisterSet::Sampler, 1, 1)));
    assert_eq!(constant("tint"), Some((RegisterSet::Float, 3, 1)));
    let vertex = "float4x4 transform;
        struct Output { float4 place : POSITION; float2 at : TEXCOORD0; };
        Output main(float4 place : POSITION, float2 at : TEXCOORD0) {
            Output output;
            output.place = mul(place, transform);
            output.at = at;
            return output;
        }";
    let vertex = compiled(vertex, "vs_2_0");
    let usages: Vec<u32> = vertex.attributes.iter().map(|own| own.usage).collect();
    assert_eq!(usages, [usage::POSITION, usage::TEXTURE_COORDINATE]);
    assert_eq!(vertex.constants[0].count, 4);
    let has = |slot| vertex.shader.outputs.iter().any(|own| own.slot == slot);
    assert!(has(slot::POSITION) && has(0));
}

#[test]
fn a_hull_shader_has_factors_for_its_patch() {
    let text = "struct Corner { float3 place : PLACE; };
        struct Factors {
            float edges[3] : SV_TessFactor;
            float inside : SV_InsideTessFactor;
        };
        Factors factors(InputPatch<Corner, 3> patch) {
            Factors made;
            made.edges[0] = made.edges[1] = made.edges[2] = patch[0].place.x;
            made.inside = 2;
            return made;
        }
        [domain(\"tri\")]
        [partitioning(\"integer\")]
        [outputtopology(\"triangle_cw\")]
        [outputcontrolpoints(3)]
        [patchconstantfunc(\"factors\")]
        Corner main(InputPatch<Corner, 3> patch, uint id : SV_OutputControlPointID) {
            return patch[id];
        }";
    let compiled = compiled(text, "hs_5_0");
    let execution = &compiled.shader.execution;
    assert_eq!(execution.vertices, 3);
    assert_eq!(execution.input, Topology::Triangles);
    assert!(execution.clockwise);
    assert_eq!(compiled.patch.len(), 4);
}

#[test]
fn a_geometry_shader_appends_to_its_stream() {
    let text = "struct Vertex { float4 place : SV_Position; float2 at : TEXCOORD; };
        [maxvertexcount(3)]
        void main(triangle Vertex given[3], inout TriangleStream<Vertex> stream) {
            for (int i = 0; i < 3; ++i) stream.Append(given[i]);
            stream.RestartStrip();
        }";
    let execution = compiled(text, "gs_5_0").shader.execution;
    assert_eq!(execution.vertices, 3);
    assert_eq!(execution.output, Topology::TriangleStrip);
}

#[test]
fn macros_and_included_files_are_followed() {
    let mut finder = |request: &Request<'_>| {
        (request.name == "tint.hlsli").then(|| {
            (
                String::from(request.name),
                b"float4 tint() { return SHADE; }".to_vec(),
            )
        })
    };
    let text = "#include \"tint.hlsli\"\nfloat4 main() : SV_Target { return tint(); }";
    let given = Source {
        macros: &[("SHADE", "float4(1, 0, 0, 1)")],
        ..source(text, "ps_5_0")
    };
    let expanded = preprocess(&given, Some(&mut finder)).unwrap();
    assert!(expanded.contains("float4(1, 0, 0, 1)"));
    assert!(compile(&given, Some(&mut finder), &Options::default()).is_ok());
    let faults = compile(&given, None, &Options::default()).unwrap_err();
    assert_eq!(faults[0].place.line, 1);
}

#[test]
fn a_fault_names_its_line() {
    let text = "float4 main() : SV_Target {\n    return missing;\n}";
    let faults = compile(&source(text, "ps_5_0"), None, &Options::default()).unwrap_err();
    assert_eq!(faults[0].place.line, 2);
    let other = Source {
        entry: "other",
        ..source("float4 main() : SV_Target { return 0; }", "ps_5_0")
    };
    assert!(compile(&other, None, &Options::default()).is_err());
}

#[test]
fn half_a_source_is_refused_and_never_a_panic() {
    let text = "cbuffer Scene { float4x4 view; };
        Texture2D<float4> picture : register(t1);
        SamplerState filter;
        [earlydepthstencil]
        float4 main(float2 at : TEXCOORD0) : SV_Target {
            float4 sum = 0;
            for (int i = 0; i < 4; ++i) sum += picture.Sample(filter, at + i, int2(1, 0));
            return mul(view, sum).wzyx;
        }";
    for length in 0..=text.len() {
        let _ = compile(
            &source(&text[..length], "ps_5_0"),
            None,
            &Options::default(),
        );
    }
}
