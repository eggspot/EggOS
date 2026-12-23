use super::preprocess::{Finder, Preprocessor, Request};
use super::types::{Layout, Marks, Member, Rule, Scalar, Struct, Type};
use super::{Dialect, Place, Result};
use alloc::rc::Rc;

fn words(dialect: Dialect, source: &str, finder: Option<&mut Finder<'_>>) -> Result<Vec<String>> {
    let mut found = finder.map(|finder| move |request: &Request<'_>| finder(request));
    let mut preprocessor = Preprocessor::new(
        dialect,
        match &mut found {
            Some(finder) => Some(finder),
            None => None,
        },
    );
    preprocessor.read("main", source)?;
    Ok(preprocessor
        .output
        .iter()
        .map(super::token::Token::spelled)
        .collect())
}

fn expanded(source: &str) -> String {
    words(Dialect::Hlsl, source, None).unwrap().join(" ")
}

#[test]
fn a_macro_takes_arguments_joins_names_and_never_repeats_itself() {
    let source = "#define ADD(a, b) ((a) + (b))\n\
                  #define JOIN(a, b) a##b\n\
                  #define SELF SELF + 1\n\
                  ADD(1, JOIN(x, 2)) SELF ADD";
    assert_eq!(expanded(source), "( ( 1 ) + ( x2 ) ) SELF + 1 ADD");
}

#[test]
fn a_condition_is_computed() {
    let source = "#define N 3\n\
                  #if defined(N) && N * 2 == 6 && !defined M\n\
                  first\n\
                  #elif 1\n\
                  second\n\
                  #else\n\
                  third\n\
                  #endif\n\
                  #ifndef N\n\
                  #if nonsense(\n\
                  #endif\n\
                  #else\n\
                  last\n\
                  #endif";
    assert_eq!(expanded(source), "first last");
}

#[test]
fn an_included_file_is_read_in_its_place() {
    let mut asked = Vec::new();
    let mut finder = |request: &Request<'_>| {
        asked.push((String::from(request.name), request.is_system));
        (request.name == "shared.hlsli").then(|| (String::from(request.name), b"inner".to_vec()))
    };
    let source = "before\n#include \"shared.hlsli\"\nafter";
    let found = words(Dialect::Hlsl, source, Some(&mut finder)).unwrap();
    assert_eq!(found, ["before", "inner", "after"]);
    let missing = words(Dialect::Hlsl, "#include <other>", Some(&mut finder));
    assert_eq!(missing.unwrap_err().place, Place { file: 0, line: 1 });
    assert_eq!(
        asked,
        [
            (String::from("shared.hlsli"), false),
            (String::from("other"), true)
        ]
    );
}

#[test]
fn a_fault_is_where_the_source_says_it_is() {
    let found = words(Dialect::Hlsl, "#line 40 \"other\"\n\n#error no", None).unwrap_err();
    assert_eq!(found.place, Place { file: 1, line: 41 });
    assert_eq!(found.text, "#error no");
    let open = words(Dialect::Hlsl, "#if 1\nx", None).unwrap_err();
    assert_eq!(open.text, "an #if has no #endif");
}

fn member(name: &str, of: Type) -> Member {
    Member {
        name: Rc::from(name),
        of,
        marks: Marks::default(),
    }
}

/// A float, a vector of three, a float, a matrix of three by three and two floats.
fn mixed() -> Struct {
    let float = Type::scalar(Scalar::Float);
    Struct {
        number: 0,
        name: Rc::from("Mixed"),
        members: vec![
            member("a", float.clone()),
            member("b", Type::vector(Scalar::Float, 3)),
            member("c", float.clone()),
            member("d", Type::matrix(Scalar::Float, 3, 3)),
            member("e", Type::array(float, Some(2))),
        ],
        methods: Vec::new(),
    }
}

#[test]
fn each_rule_has_its_own_places() {
    let expected = [
        (Rule::Std140, [0, 16, 28, 32, 80], 112),
        (Rule::Std430, [0, 16, 28, 32, 80], 96),
        (Rule::Tight, [0, 4, 16, 20, 56], 64),
        (Rule::Constants, [0, 4, 16, 32, 80], 100),
        (Rule::Registers, [0, 16, 32, 48, 96], 116),
    ];
    for (rule, offsets, bytes) in expected {
        let layout = Layout {
            rule,
            is_interleaved: false,
        };
        let of = mixed();
        assert_eq!(layout.offsets(&of), offsets, "{rule:?}");
        let extent = layout.extent(&Type::Struct(Rc::new(of)));
        assert_eq!(extent.bytes, bytes, "{rule:?}");
    }
}

#[test]
fn a_vector_of_direct3d_never_crosses_a_register() {
    let of = Struct {
        members: vec![
            member("a", Type::vector(Scalar::Float, 3)),
            member("b", Type::vector(Scalar::Float, 2)),
            member("c", Type::vector(Scalar::Float, 2)),
        ],
        ..mixed()
    };
    let layout = Layout {
        rule: Rule::Constants,
        is_interleaved: true,
    };
    assert_eq!(layout.offsets(&of), [0, 16, 24]);
}
