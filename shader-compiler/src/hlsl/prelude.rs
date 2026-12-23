//! The functions of HLSL that are written in HLSL, read when the first of them is called.

use crate::source::compile::Compiler;
use crate::source::tree::{Item, Name};
use crate::source::value::Operand;
use crate::source::{Dialect, Place, Result, parse, token};
use alloc::rc::Rc;
use alloc::string::String;
use core::fmt::Write;

const NAMES: [&str; 14] = [
    "lit",
    "dst",
    "D3DCOLORtoUBYTE4",
    "msad4",
    "ProcessIsolineTessFactors",
    "ProcessQuadTessFactorsAvg",
    "ProcessQuadTessFactorsMax",
    "ProcessQuadTessFactorsMin",
    "Process2DQuadTessFactorsAvg",
    "Process2DQuadTessFactorsMax",
    "Process2DQuadTessFactorsMin",
    "ProcessTriTessFactorsAvg",
    "ProcessTriTessFactorsMax",
    "ProcessTriTessFactorsMin",
];

const SOURCE: &str = "
float4 lit(float diffuse, float specular, float power) {
    float shine = diffuse < 0 || specular < 0 ? 0 : pow(specular, power);
    return float4(1, max(diffuse, 0), shine, 1);
}
float4 dst(float4 a, float4 b) { return float4(1, a.y * b.y, a.z, b.w); }
int4 D3DCOLORtoUBYTE4(float4 colour) { return int4(colour.zyxw * 255.001953); }
uint4 msad4(uint reference, uint2 source, uint4 sum) {
    uint4 windows = uint4(source.x,
        source.x >> 8 | source.y << 24, source.x >> 16 | source.y << 16,
        source.x >> 24 | source.y << 8);
    for (uint place = 0; place < 32; place += 8) {
        int wanted = reference >> place & 255;
        int4 found = windows >> place & 255;
        sum += wanted == 0 ? 0 : uint4(abs(found - wanted));
    }
    return sum;
}
void ProcessIsolineTessFactors(float detail, float density,
    out float rounded_detail, out float rounded_density) {
    rounded_detail = eggos_rounded_factor(clamp(detail, 1, 64));
    rounded_density = ceil(clamp(density, 1, 64));
}
";

/// The functions for whole patches, one for each way the edges are put together.
fn write_factors(source: &mut String) -> core::fmt::Result {
    let ways = [
        (
            "Avg",
            "(e.x + e.y + e.z + e.w) / 4",
            "float2((e.y + e.w) / 2, (e.x + e.z) / 2)",
            "(e.x + e.y + e.z) / 3",
        ),
        (
            "Max",
            "max(max(e.x, e.y), max(e.z, e.w))",
            "float2(max(e.y, e.w), max(e.x, e.z))",
            "max(max(e.x, e.y), e.z)",
        ),
        (
            "Min",
            "min(min(e.x, e.y), min(e.z, e.w))",
            "float2(min(e.y, e.w), min(e.x, e.z))",
            "min(min(e.x, e.y), e.z)",
        ),
    ];
    for (way, quad, quad_by_axis, triangle) in ways {
        let shapes = [
            ("Quad", "float4", "float2", "float", quad),
            ("2DQuad", "float4", "float2", "float2", quad_by_axis),
            ("Tri", "float3", "float", "float", triangle),
        ];
        for (shape, edges, inside, scale, sum) in shapes {
            write!(
                source,
                "void Process{shape}TessFactors{way}({edges} raw, {scale} scale, \
                 out {edges} outer, out {inside} inner, out {inside} exact) {{ \
                 {edges} e = clamp(raw, 1, 64); outer = eggos_rounded_factor(e); \
                 exact = clamp(scale * ({sum}), 1, 64); inner = eggos_rounded_factor(exact); }}"
            )?;
        }
    }
    Ok(())
}

fn declare(compiler: &mut Compiler<'_>, place: Place) -> Result<()> {
    let mut source = String::from(SOURCE);
    if write_factors(&mut source).is_err() {
        return Ok(());
    }
    let items = parse::parse(
        Dialect::Hlsl,
        token::tokens(&source, place.file, place.line),
    )?;
    compiler.outside(|compiler| {
        for item in &items {
            if let Item::Function(syntax) = item {
                compiler.declare_function(syntax)?;
            }
        }
        Ok(())
    })
}

/// Calls one of these functions; `None` when `name` is none or takes other arguments.
pub(super) fn call(
    compiler: &mut Compiler<'_>,
    name: &Name,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    if !NAMES.contains(&&**name) {
        return Ok(None);
    }
    if !compiler.hlsl.has_prelude {
        compiler.hlsl.has_prelude = true;
        declare(compiler, place)?;
    }
    let functions = compiler.functions.get(name).cloned().unwrap_or_default();
    match Compiler::best(&functions, arguments, Dialect::Hlsl) {
        Some(at) => {
            let function = Rc::clone(&functions[at]);
            compiler
                .call(&function, None, arguments.to_vec(), place)
                .map(Some)
        }
        None => Ok(None),
    }
}
