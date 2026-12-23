//! Cuts a source into tokens.

use super::Place;
use super::types::Scalar;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

/// What a token is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Name(Rc<str>),
    /// As it is written, its suffix included.
    Number(Rc<str>),
    /// What stands between the quotes.
    Text(Rc<str>),
    Mark(&'static str),
    /// A character no token starts with.
    Unknown(char),
}

/// The macros a token came out of, which don't replace it again.
#[derive(Debug, Clone, Default)]
pub struct Hidden(Option<Rc<(Rc<str>, Hidden)>>);

impl Hidden {
    /// Whether the macro `name` is among them.
    pub fn contains(&self, name: &str) -> bool {
        let mut left = &self.0;
        while let Some(node) = left {
            if &*node.0 == name {
                return true;
            }
            left = &node.1.0;
        }
        false
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// These and `name`.
    pub fn with(&self, name: &Rc<str>) -> Self {
        Self(Some(Rc::new((name.clone(), self.clone()))))
    }
}

/// A token and how it stands in its source.
#[derive(Debug, Clone)]
pub struct Token {
    pub kind: Kind,
    pub place: Place,
    /// Nothing but space comes before it on its line.
    pub is_first: bool,
    pub is_spaced: bool,
    pub hidden: Hidden,
}

impl Token {
    /// The token as it is written.
    pub fn spelled(&self) -> String {
        match &self.kind {
            Kind::Name(text) | Kind::Number(text) => String::from(&**text),
            Kind::Text(text) => alloc::format!("\"{text}\""),
            Kind::Mark(mark) => String::from(*mark),
            Kind::Unknown(character) => String::from(*character),
        }
    }

    /// Whether it is the mark `mark`.
    pub fn is(&self, mark: &str) -> bool {
        matches!(self.kind, Kind::Mark(found) if found == mark)
    }

    /// Its text when it is a name.
    pub fn name(&self) -> Option<&Rc<str>> {
        match &self.kind {
            Kind::Name(name) => Some(name),
            _ => None,
        }
    }
}

/// Every mark, the longer ones before those they start with.
const MARKS: [&str; 49] = [
    "<<=", ">>=", "...", "##", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "^^", "++", "--",
    "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "::", "#", "(", ")", "[", "]", "{", "}", ".",
    ",", ";", ":", "?", "+", "-", "*", "/", "%", "<", ">", "=", "!", "~", "&", "|", "^",
];

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

struct Lexer<'a> {
    bytes: &'a [u8],
    /// The line of each byte.
    lines: &'a [u32],
    at: usize,
}

/// `source` without the ends of lines a backslash joins, and the line each byte was on.
fn joined(source: &str, first_line: u32) -> (String, Vec<u32>) {
    let mut text = String::with_capacity(source.len());
    let mut lines = Vec::with_capacity(source.len());
    let mut line = first_line;
    let mut characters = source.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\' {
            let mut ahead = characters.clone();
            let mut next = ahead.next();
            if next == Some('\r') {
                next = ahead.next();
            }
            if next == Some('\n') {
                characters = ahead;
                line += 1;
                continue;
            }
        }
        text.push(character);
        lines.resize(text.len(), line);
        if character == '\n' {
            line += 1;
        }
    }
    (text, lines)
}

/// The tokens of `source`, whose first line has the number `first_line`.
pub fn tokens(source: &str, file: u16, first_line: u32) -> Vec<Token> {
    let (text, lines) = joined(source, first_line);
    let mut lexer = Lexer {
        bytes: text.as_bytes(),
        lines: &lines,
        at: 0,
    };
    let mut tokens = Vec::new();
    loop {
        let (is_spaced, is_new_line) = lexer.skip_space();
        let start = lexer.at;
        let Some(&line) = lexer.lines.get(start) else {
            return tokens;
        };
        let kind = lexer.token(&text);
        tokens.push(Token {
            kind,
            place: Place { file, line },
            is_first: is_new_line || start == 0 || tokens.is_empty(),
            is_spaced,
            hidden: Hidden::default(),
        });
    }
}

impl Lexer<'_> {
    fn byte(&self, further: usize) -> u8 {
        self.bytes.get(self.at + further).copied().unwrap_or(0)
    }

    /// Goes past space and comments: whether there was any, and whether a line ended in it.
    fn skip_space(&mut self) -> (bool, bool) {
        let start = self.at;
        let mut is_new_line = false;
        loop {
            match (self.byte(0), self.byte(1)) {
                (b'/', b'/') => {
                    while self.at < self.bytes.len() && self.byte(0) != b'\n' {
                        self.at += 1;
                    }
                }
                (b'/', b'*') => {
                    self.at += 2;
                    while self.at < self.bytes.len() && (self.byte(0), self.byte(1)) != (b'*', b'/')
                    {
                        self.at += 1;
                    }
                    self.at = (self.at + 2).min(self.bytes.len());
                }
                (byte, _) if self.at < self.bytes.len() && (byte <= b' ' || byte == 0x7f) => {
                    is_new_line |= byte == b'\n';
                    self.at += 1;
                }
                (0xef, 0xbb) if self.byte(2) == 0xbf => self.at += 3,
                _ => return (self.at > start, is_new_line),
            }
        }
    }

    fn token(&mut self, text: &str) -> Kind {
        let start = self.at;
        let first = self.byte(0);
        if first.is_ascii_digit() || first == b'.' && self.byte(1).is_ascii_digit() {
            self.at = number_end(self.bytes, start);
            return Kind::Number(Rc::from(&text[start..self.at]));
        }
        if is_word(first) {
            while is_word(self.byte(0)) {
                self.at += 1;
            }
            return Kind::Name(Rc::from(&text[start..self.at]));
        }
        if first == b'"' {
            self.at += 1;
            while self.at < self.bytes.len() && !matches!(self.byte(0), b'"' | b'\n') {
                self.at += 1 + usize::from(self.byte(0) == b'\\' && self.byte(1) == b'"');
            }
            let end = self.at.min(self.bytes.len());
            self.at = (end + 1).min(self.bytes.len());
            return Kind::Text(Rc::from(text.get(start + 1..end).unwrap_or("")));
        }
        for mark in MARKS {
            if self.bytes[start..].starts_with(mark.as_bytes()) {
                self.at += mark.len();
                return Kind::Mark(mark);
            }
        }
        let character = text[start..].chars().next().unwrap_or('?');
        self.at += character.len_utf8();
        Kind::Unknown(character)
    }
}

/// Whether the point before `at` belongs to the number: `1.f` does it, `1.xxx` picks parts.
fn is_fraction(bytes: &[u8], at: usize) -> bool {
    let rest = &bytes[at.min(bytes.len())..];
    let length = rest.iter().take_while(|&&byte| is_word(byte)).count();
    match &rest[..length] {
        [] | [b'0'..=b'9', ..] => true,
        [b'e' | b'E'] => matches!(rest.get(1), Some(b'+' | b'-')),
        [b'e' | b'E', next, ..] => next.is_ascii_digit(),
        word => matches!(
            word,
            b"f" | b"F" | b"h" | b"H" | b"l" | b"L" | b"lf" | b"LF" | b"hf" | b"HF"
        ),
    }
}

/// Where the number that starts at `start` ends; letters right after it stay with it.
fn number_end(bytes: &[u8], start: usize) -> usize {
    let byte = |at: usize| bytes.get(at).copied().unwrap_or(0);
    let mut at = start;
    let is_hexadecimal = byte(at) == b'0' && matches!(byte(at + 1), b'x' | b'X');
    if !is_hexadecimal {
        while byte(at).is_ascii_digit() {
            at += 1;
        }
        if byte(at) == b'.' && is_fraction(bytes, at + 1) {
            at += 1;
            while byte(at).is_ascii_digit() {
                at += 1;
            }
        }
        let is_signed = matches!(byte(at + 1), b'+' | b'-');
        if matches!(byte(at), b'e' | b'E') && is_signed && byte(at + 2).is_ascii_digit() {
            at += 2;
        }
    }
    while is_word(byte(at)) {
        at += 1;
    }
    at
}

/// A number's value and type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    Integer { bits: u64, of: Scalar },
    Float { value: f64, of: Scalar },
}

/// What the number written `text` is; `None` when it isn't one.
pub fn number(text: &str) -> Option<Number> {
    let lower = text.to_ascii_lowercase();
    if let Some(digits) = lower.strip_prefix("0x") {
        let end = digits.trim_end_matches(['u', 'l', 's']);
        let bits = u64::from_str_radix(end, 16).ok()?;
        return Some(integer(bits, &digits[end.len()..], true));
    }
    let end = lower
        .find(|character: char| !matches!(character, '0'..='9' | '.' | 'e' | '+' | '-'))
        .unwrap_or(lower.len());
    let (digits, suffix) = lower.split_at(end);
    let is_float = digits.contains(['.', 'e']) || suffix.starts_with(['f', 'h']);
    if is_float {
        let of = match suffix {
            "" | "f" => Scalar::Float,
            "h" | "hf" => Scalar::Half,
            "l" | "lf" => Scalar::Double,
            _ => return None,
        };
        let value = digits.parse().ok()?;
        return Some(Number::Float { value, of });
    }
    if !suffix
        .chars()
        .all(|letter| matches!(letter, 'u' | 'l' | 's'))
    {
        return None;
    }
    let bits = match digits.strip_prefix('0') {
        Some(octal) if !octal.is_empty() => u64::from_str_radix(octal, 8).ok()?,
        _ => digits.parse().ok()?,
    };
    Some(integer(bits, suffix, false))
}

fn integer(bits: u64, suffix: &str, is_hexadecimal: bool) -> Number {
    let is_unsigned = suffix.contains('u');
    let is_long = suffix.contains("ll") || suffix.contains("ul") || suffix.contains("lu");
    let of = match (is_unsigned, is_long || bits > u64::from(u32::MAX)) {
        (true, true) => Scalar::Uint64,
        (false, true) => Scalar::Int64,
        (true, false) if suffix.contains('s') => Scalar::Uint16,
        (false, false) if suffix.contains('s') => Scalar::Int16,
        (true, false) => Scalar::Uint,
        (false, false) if !is_hexadecimal && bits > i32::MAX as u64 => Scalar::Uint,
        (false, false) => Scalar::Int,
    };
    Number::Integer { bits, of }
}
