use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

const MAX_EXPRESSION: usize = 2048;
const MAX_TOKENS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    NotEq,
    Gt,
    Gte,
    Lt,
    Lte,
    In,
    NotIn,
    Not,
    And,
    Or,
    Open,
    Close,
    NotWord,
}

enum Literal {
    String(Vec<u16>),
    Number(f64),
    Bool(bool),
    Null,
}

enum Token<'a> {
    Op(Op),
    Literal(Literal),
    Key(&'a str),
}

enum Node<'a> {
    Literal(Literal),
    Key(&'a str),
    Not(Box<Node<'a>>),
    Binary(Op, Box<Node<'a>>, Box<Node<'a>>),
}

pub(super) fn evaluate(expression: &str, context: &Value) -> bool {
    let Ok(tokens) = tokenize(expression) else {
        return false;
    };
    let mut parser = Parser {
        tokens: tokens.into_iter().peekable(),
    };
    let Ok(tree) = parser.or() else { return false };
    parser.tokens.peek().is_none() && eval(&tree, context).is_ok_and(|value| value.truthy())
}

pub(super) fn whitespace(c: char) -> bool {
    matches!(c, '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn tokenize(expression: &str) -> Result<Vec<Token<'_>>, ()> {
    static IDENTIFIER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_.:-]{0,255}").unwrap());
    static NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?").unwrap());
    const OPERATORS: &[(&str, Op)] = &[
        ("===", Op::Eq),
        ("!==", Op::NotEq),
        ("&&", Op::And),
        ("||", Op::Or),
        ("==", Op::Eq),
        ("!=", Op::NotEq),
        (">=", Op::Gte),
        ("<=", Op::Lte),
        (">", Op::Gt),
        ("<", Op::Lt),
        ("!", Op::Not),
        ("(", Op::Open),
        (")", Op::Close),
    ];
    if !(1..=MAX_EXPRESSION).contains(&expression.encode_utf16().count()) {
        return Err(());
    }
    let mut tokens = Vec::new();
    let mut remaining = expression;
    loop {
        remaining = remaining.trim_start_matches(whitespace);
        if remaining.is_empty() {
            return Ok(tokens);
        }
        // The EOF marker consumes one slot in the original token budget.
        if tokens.len() >= MAX_TOKENS - 1 {
            return Err(());
        }
        if let Some((prefix, op)) = OPERATORS
            .iter()
            .find(|(prefix, _)| remaining.starts_with(prefix))
        {
            tokens.push(Token::Op(*op));
            remaining = &remaining[prefix.len()..];
            continue;
        }
        if remaining.starts_with(['"', '\'']) {
            let (literal, consumed) = quoted(remaining)?;
            tokens.push(Token::Literal(Literal::String(literal)));
            remaining = &remaining[consumed..];
            continue;
        }
        let ident = IDENTIFIER.find(remaining);
        let number = NUMBER.find(remaining);
        if let Some(number) = number
            && ident.is_none_or(|ident| number.len() >= ident.len())
        {
            let value = number.as_str().parse::<f64>().map_err(|_| ())?;
            tokens.push(Token::Literal(Literal::Number(value)));
            remaining = &remaining[number.end()..];
            continue;
        }
        let ident = ident.ok_or(())?;
        tokens.push(match ident.as_str() {
            "true" => Token::Literal(Literal::Bool(true)),
            "false" => Token::Literal(Literal::Bool(false)),
            "null" => Token::Literal(Literal::Null),
            "in" => Token::Op(Op::In),
            "not" => Token::Op(Op::NotWord),
            value => Token::Key(value),
        });
        remaining = &remaining[ident.end()..];
    }
}

fn quoted(source: &str) -> Result<(Vec<u16>, usize), ()> {
    let mut chars = source.char_indices();
    let (_, quote) = chars.next().ok_or(())?;
    let mut text = Vec::new();
    while let Some((offset, c)) = chars.next() {
        match c {
            c if c == quote => return Ok((text, offset + 1)),
            '\\' => match chars.next().ok_or(())?.1 {
                'u' => {
                    let mut code = 0u16;
                    for _ in 0..4 {
                        let digit = chars.next().ok_or(())?.1.to_digit(16).ok_or(())?;
                        code = code * 16 + digit as u16;
                    }
                    text.push(code);
                }
                'b' => text.push(8),
                'f' => text.push(12),
                'n' => text.push(10),
                'r' => text.push(13),
                't' => text.push(9),
                '\\' => text.push(92),
                c if c == quote => text.push(c as u16),
                _ => return Err(()),
            },
            '\u{0}'..='\u{1f}' => return Err(()),
            c => text.extend_from_slice(c.encode_utf16(&mut [0u16; 2])),
        }
    }
    Err(())
}

struct Parser<'a> {
    tokens: std::iter::Peekable<std::vec::IntoIter<Token<'a>>>,
}

impl<'a> Parser<'a> {
    fn peek(&mut self) -> Option<Op> {
        match self.tokens.peek() {
            Some(Token::Op(op)) => Some(*op),
            _ => None,
        }
    }

    fn take(&mut self, op: Op) -> bool {
        if self.peek() != Some(op) {
            return false;
        }
        self.tokens.next();
        true
    }

    fn primary(&mut self) -> Result<Node<'a>, ()> {
        match self.tokens.next() {
            Some(Token::Literal(value)) => Ok(Node::Literal(value)),
            Some(Token::Key(value)) => Ok(Node::Key(value)),
            Some(Token::Op(Op::Open)) => {
                let node = self.or()?;
                if self.take(Op::Close) {
                    Ok(node)
                } else {
                    Err(())
                }
            }
            _ => Err(()),
        }
    }

    fn unary(&mut self) -> Result<Node<'a>, ()> {
        if self.take(Op::Not) {
            Ok(Node::Not(Box::new(self.unary()?)))
        } else {
            self.primary()
        }
    }

    fn compare(&mut self) -> Result<Node<'a>, ()> {
        let left = self.unary()?;
        let op = match self.peek() {
            Some(Op::NotWord) => {
                self.tokens.next();
                if !self.take(Op::In) {
                    return Err(());
                }
                Op::NotIn
            }
            Some(op @ (Op::Eq | Op::NotEq | Op::Gt | Op::Gte | Op::Lt | Op::Lte | Op::In)) => {
                self.tokens.next();
                op
            }
            _ => return Ok(left),
        };
        Ok(Node::Binary(op, Box::new(left), Box::new(self.unary()?)))
    }

    fn and(&mut self) -> Result<Node<'a>, ()> {
        let mut node = self.compare()?;
        while self.take(Op::And) {
            node = Node::Binary(Op::And, Box::new(node), Box::new(self.compare()?));
        }
        Ok(node)
    }

    fn or(&mut self) -> Result<Node<'a>, ()> {
        let mut node = self.and()?;
        while self.take(Op::Or) {
            node = Node::Binary(Op::Or, Box::new(node), Box::new(self.and()?));
        }
        Ok(node)
    }
}

enum Js<'a> {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(Cow<'a, [u16]>),
    Array(&'a Vec<Value>),
    Object(&'a Map<String, Value>),
}

impl<'a> From<&'a Value> for Js<'a> {
    fn from(value: &'a Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(*value),
            Value::Number(value) => Self::Number(value.as_f64().unwrap_or(f64::NAN)),
            Value::String(value) => Self::String(Cow::Owned(value.encode_utf16().collect())),
            Value::Array(items) => Self::Array(items),
            Value::Object(items) => Self::Object(items),
        }
    }
}

impl<'a> Js<'a> {
    fn truthy(&self) -> bool {
        match self {
            Js::Undefined | Js::Null => false,
            Js::Bool(value) => *value,
            Js::Number(value) => *value != 0.0 && !value.is_nan(),
            Js::String(value) => !value.is_empty(),
            _ => true,
        }
    }

    fn js_type(&self) -> u8 {
        match self {
            Self::Undefined => 0,
            Self::Bool(_) => 1,
            Self::Number(_) => 2,
            Self::String(_) => 3,
            Self::Null | Self::Object(_) | Self::Array(_) => 4,
        }
    }

    fn equal(&self, other: &Self, same_value_zero: bool) -> bool {
        match (self, other) {
            (Self::Undefined, Self::Undefined) | (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Number(a), Self::Number(b)) => {
                a == b || (same_value_zero && a.is_nan() && b.is_nan())
            }
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => std::ptr::eq(*a, *b),
            (Self::Array(a), Self::Array(b)) => std::ptr::eq(*a, *b),
            _ => false,
        }
    }

    fn primitive(self) -> Result<Self, ()> {
        let value = match self {
            Self::Object(items) if items.contains_key("toString") => return Err(()),
            Self::Object(_) => "[object Object]".encode_utf16().collect(),
            Self::Array(items) => {
                let mut joined = Vec::new();
                for (index, item) in items.iter().enumerate() {
                    if index != 0 {
                        joined.push(b',' as u16);
                    }
                    if !item.is_null() {
                        joined.extend_from_slice(&Self::from(item).string()?);
                    }
                }
                joined
            }
            other => return Ok(other),
        };
        Ok(Self::String(Cow::Owned(value)))
    }

    fn string(self) -> Result<Cow<'a, [u16]>, ()> {
        let value = match self.primitive()? {
            Self::String(value) => return Ok(value),
            Self::Undefined => "undefined".into(),
            Self::Null => "null".into(),
            Self::Bool(value) => value.to_string(),
            Self::Number(value) => format_number(value),
            _ => return Err(()),
        };
        Ok(Cow::Owned(value.encode_utf16().collect()))
    }

    fn number(self) -> f64 {
        match self {
            Self::Number(value) => value,
            Self::Bool(value) => f64::from(u8::from(value)),
            Self::Null => 0.0,
            Self::String(value) => {
                String::from_utf16(&value).map_or(f64::NAN, |value| parse_number(&value))
            }
            _ => f64::NAN,
        }
    }
}

fn format_number(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    if value == f64::INFINITY {
        return "Infinity".into();
    }
    if value == f64::NEG_INFINITY {
        return "-Infinity".into();
    }
    if (1e-6..1e21).contains(&value.abs()) || value.is_nan() {
        return value.to_string();
    }
    let raw = format!("{value:e}");
    let Some((significand, exponent)) = raw.split_once('e') else {
        return raw;
    };
    if exponent.starts_with('-') {
        raw
    } else {
        format!("{significand}e+{exponent}")
    }
}

fn parse_number(value: &str) -> f64 {
    let value = value.trim_matches(whitespace);
    match value {
        "" => return 0.0,
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(digits) = value.strip_prefix(prefix)
            && !digits.is_empty()
        {
            return digits
                .chars()
                .try_fold(0.0, |number, digit| {
                    digit
                        .to_digit(radix)
                        .map(|digit| number * f64::from(radix) + f64::from(digit))
                })
                .unwrap_or(f64::NAN);
        }
    }
    if value
        .bytes()
        .any(|byte| byte.is_ascii_alphabetic() && !matches!(byte, b'e' | b'E'))
    {
        return f64::NAN;
    }
    value.parse().unwrap_or(f64::NAN)
}

fn context_value<'a>(context: &'a Value, key: &str) -> Js<'a> {
    match context {
        Value::Object(map) => map.get(key).map(Js::from).unwrap_or(Js::Undefined),
        Value::Array(values) if key == "length" => Js::Number(values.len() as f64),
        Value::Array(values) => key
            .parse::<usize>()
            .ok()
            .filter(|index| index.to_string() == key)
            .and_then(|index| values.get(index))
            .map(Js::from)
            .unwrap_or(Js::Undefined),
        _ => Js::Undefined,
    }
}

fn eval<'a>(node: &'a Node<'a>, context: &'a Value) -> Result<Js<'a>, ()> {
    let value = match node {
        Node::Literal(Literal::String(value)) => Js::String(Cow::Borrowed(value)),
        Node::Literal(Literal::Number(value)) => Js::Number(*value),
        Node::Literal(Literal::Bool(value)) => Js::Bool(*value),
        Node::Literal(Literal::Null) => Js::Null,
        Node::Key(key) => context_value(context, key),
        Node::Not(node) => Js::Bool(!eval(node, context)?.truthy()),
        Node::Binary(Op::And, a, b) => {
            Js::Bool(eval(a, context)?.truthy() && eval(b, context)?.truthy())
        }
        Node::Binary(Op::Or, a, b) => {
            Js::Bool(eval(a, context)?.truthy() || eval(b, context)?.truthy())
        }
        Node::Binary(op, a, b) => Js::Bool(compare(*op, eval(a, context)?, eval(b, context)?)?),
    };
    Ok(value)
}

fn compare(op: Op, left: Js<'_>, right: Js<'_>) -> Result<bool, ()> {
    Ok(match op {
        Op::Eq => left.equal(&right, false),
        Op::NotEq => !left.equal(&right, false),
        Op::In | Op::NotIn => {
            let found = match right {
                Js::Array(values) => values.iter().any(|item| left.equal(&Js::from(item), true)),
                Js::Object(values) => {
                    String::from_utf16(&left.string()?).is_ok_and(|key| values.contains_key(&key))
                }
                _ => false,
            };
            (op == Op::In) == found
        }
        Op::Gt | Op::Gte | Op::Lt | Op::Lte if left.js_type() == right.js_type() => {
            let order = match (left.primitive()?, right.primitive()?) {
                (Js::String(a), Js::String(b)) => Some(a.cmp(&b)),
                (a, b) => a.number().partial_cmp(&b.number()),
            };
            matches!(
                (op, order),
                (Op::Gt | Op::Gte, Some(Ordering::Greater))
                    | (Op::Lt | Op::Lte, Some(Ordering::Less))
                    | (Op::Gte | Op::Lte, Some(Ordering::Equal))
            )
        }
        _ => false,
    })
}
