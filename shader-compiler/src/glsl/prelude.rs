//! What GLSL's older versions give every program: state of the fixed pipeline as uniforms, the
//! attributes with fixed places, and `ftransform`. It is written in GLSL and declared a name at
//! a time, when a program uses it.

use super::interface;
use crate::ir::Stage;
use crate::source::compile::{Compiler, Symbol};
use crate::source::tree::{Item, Name, TypeName};
use crate::source::types::Type;
use crate::source::{Dialect, Result, parse, token};
use alloc::rc::Rc;
use alloc::vec::Vec;

const TYPES: [&str; 9] = [
    "gl_DepthRangeParameters",
    "gl_PointParameters",
    "gl_MaterialParameters",
    "gl_LightSourceParameters",
    "gl_LightModelParameters",
    "gl_LightModelProducts",
    "gl_LightProducts",
    "gl_FogParameters",
    "gl_AlphaParameters",
];

const SHARED: &str = "
struct gl_DepthRangeParameters { float near; float far; float diff; };
uniform gl_DepthRangeParameters gl_DepthRange;
uniform vec4 gl_WindowTransform;
uniform bool gl_IsTwoSided;
uniform int gl_NumSamples;
struct gl_AlphaParameters { float reference; };
uniform gl_AlphaParameters gl_AlphaTest;
uniform mat4 gl_ModelViewMatrix;
uniform mat4 gl_ProjectionMatrix;
uniform mat4 gl_ModelViewProjectionMatrix;
uniform mat4 gl_TextureMatrix[8];
uniform mat3 gl_NormalMatrix;
uniform mat4 gl_ModelViewMatrixInverse;
uniform mat4 gl_ProjectionMatrixInverse;
uniform mat4 gl_ModelViewProjectionMatrixInverse;
uniform mat4 gl_TextureMatrixInverse[8];
uniform mat4 gl_ModelViewMatrixTranspose;
uniform mat4 gl_ProjectionMatrixTranspose;
uniform mat4 gl_ModelViewProjectionMatrixTranspose;
uniform mat4 gl_TextureMatrixTranspose[8];
uniform mat4 gl_ModelViewMatrixInverseTranspose;
uniform mat4 gl_ProjectionMatrixInverseTranspose;
uniform mat4 gl_ModelViewProjectionMatrixInverseTranspose;
uniform mat4 gl_TextureMatrixInverseTranspose[8];
uniform float gl_NormalScale;
uniform vec4 gl_ClipPlane[8];
struct gl_PointParameters {
    float size; float sizeMin; float sizeMax; float fadeThresholdSize;
    float distanceConstantAttenuation; float distanceLinearAttenuation;
    float distanceQuadraticAttenuation;
};
uniform gl_PointParameters gl_Point;
struct gl_MaterialParameters {
    vec4 emission; vec4 ambient; vec4 diffuse; vec4 specular; float shininess;
};
uniform gl_MaterialParameters gl_FrontMaterial;
uniform gl_MaterialParameters gl_BackMaterial;
struct gl_LightSourceParameters {
    vec4 ambient; vec4 diffuse; vec4 specular; vec4 position; vec4 halfVector;
    vec3 spotDirection; float spotExponent; float spotCutoff; float spotCosCutoff;
    float constantAttenuation; float linearAttenuation; float quadraticAttenuation;
};
uniform gl_LightSourceParameters gl_LightSource[8];
struct gl_LightModelParameters { vec4 ambient; };
uniform gl_LightModelParameters gl_LightModel;
struct gl_LightModelProducts { vec4 sceneColor; };
uniform gl_LightModelProducts gl_FrontLightModelProduct;
uniform gl_LightModelProducts gl_BackLightModelProduct;
struct gl_LightProducts { vec4 ambient; vec4 diffuse; vec4 specular; };
uniform gl_LightProducts gl_FrontLightProduct[8];
uniform gl_LightProducts gl_BackLightProduct[8];
uniform vec4 gl_TextureEnvColor[8];
uniform vec4 gl_EyePlaneS[8];
uniform vec4 gl_EyePlaneT[8];
uniform vec4 gl_EyePlaneR[8];
uniform vec4 gl_EyePlaneQ[8];
uniform vec4 gl_ObjectPlaneS[8];
uniform vec4 gl_ObjectPlaneT[8];
uniform vec4 gl_ObjectPlaneR[8];
uniform vec4 gl_ObjectPlaneQ[8];
struct gl_FogParameters { vec4 color; float density; float start; float end; float scale; };
uniform gl_FogParameters gl_Fog;
";

const VERTEX: &str = "
layout(location = 0) attribute vec4 gl_Vertex;
layout(location = 2) attribute vec3 gl_Normal;
layout(location = 3) attribute vec4 gl_Color;
layout(location = 4) attribute vec4 gl_SecondaryColor;
layout(location = 5) attribute float gl_FogCoord;
layout(location = 8) attribute vec4 gl_MultiTexCoord0;
layout(location = 9) attribute vec4 gl_MultiTexCoord1;
layout(location = 10) attribute vec4 gl_MultiTexCoord2;
layout(location = 11) attribute vec4 gl_MultiTexCoord3;
layout(location = 12) attribute vec4 gl_MultiTexCoord4;
layout(location = 13) attribute vec4 gl_MultiTexCoord5;
layout(location = 14) attribute vec4 gl_MultiTexCoord6;
layout(location = 15) attribute vec4 gl_MultiTexCoord7;
vec4 ftransform() { return gl_ModelViewProjectionMatrix * gl_Vertex; }
";

/// Whether `name` is a type declared here.
pub(crate) fn is_type(name: &str) -> bool {
    TYPES.contains(&name)
}

fn declares(item: &Item, name: &str) -> bool {
    match item {
        Item::Function(function) => &*function.name == name,
        Item::Declare(declaration) => {
            let is_struct = match &declaration.of.name {
                TypeName::Struct(of) => &*of.name == name,
                TypeName::Named(_) => false,
            };
            is_struct || declaration.names.iter().any(|own| &*own.name == name)
        }
        _ => false,
    }
}

/// Declares `name` when it is one of these; whether it is.
pub(crate) fn declare(compiler: &mut Compiler<'_>, name: &str) -> Result<bool> {
    if compiler.glsl.prelude.is_empty() {
        let mut items = Vec::new();
        let sources = match compiler.stage {
            Stage::Vertex => &[SHARED, VERTEX][..],
            _ => &[SHARED][..],
        };
        for source in sources {
            items.extend(parse::parse(Dialect::Glsl, token::tokens(source, 0, 0))?);
        }
        compiler.glsl.prelude = Rc::from(items);
    }
    let prelude = compiler.glsl.prelude.clone();
    let Some(item) = prelude.iter().find(|item| declares(item, name)) else {
        return Ok(false);
    };
    compiler.outside(|compiler| {
        compiler.before_all(|compiler| interface::item(compiler, item))?;
        Ok(true)
    })
}

/// The type `name` when it is one of these.
pub(crate) fn named(compiler: &mut Compiler<'_>, name: &Name) -> Result<Option<Type>> {
    if !is_type(name) || !declare(compiler, name)? {
        return Ok(None);
    }
    Ok(match compiler.symbol(name) {
        Some(Symbol::Type(of)) => Some(of.clone()),
        _ => None,
    })
}
