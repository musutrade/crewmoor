//! Decode a Bash AST ANSI-C quoted word without evaluating shell code.
use crate::Result;
use std::{iter::Peekable, str::Chars};

pub(super) fn decode(source: &str) -> Result<String> {
    let source = source
        .strip_prefix("$'")
        .and_then(|s| s.strip_suffix('\''))
        .ok_or("invalid ANSI-C quoted word")?;
    let mut chars = source.chars().peekable();
    let mut bytes = Vec::new();
    while let Some(character) = chars.next() {
        if character == '\\' {
            escape(&mut chars, &mut bytes)?;
        } else {
            push_char(&mut bytes, character)?;
        }
    }
    String::from_utf8(bytes).map_err(|_| "non-UTF8 ANSI-C byte escape is unsupported".into())
}
fn push_char(bytes: &mut Vec<u8>, character: char) -> Result<()> {
    if character == '\0' {
        return Err("ANSI-C NUL truncation is unsupported".into());
    }
    let mut buf = [0u8; 4];
    bytes.extend_from_slice(character.encode_utf8(&mut buf).as_bytes());
    Ok(())
}
fn push_byte(bytes: &mut Vec<u8>, byte: u8) -> Result<()> {
    if byte == 0 {
        return Err("ANSI-C NUL truncation is unsupported".into());
    }
    bytes.push(byte);
    Ok(())
}
fn escape(chars: &mut Peekable<Chars<'_>>, bytes: &mut Vec<u8>) -> Result<()> {
    let escape = chars.next().ok_or("incomplete ANSI-C escape")?;
    const SIMPLE: [(char, char); 13] = [
        ('a', '\u{7}'),
        ('b', '\u{8}'),
        ('e', '\u{1b}'),
        ('E', '\u{1b}'),
        ('f', '\u{c}'),
        ('n', '\n'),
        ('r', '\r'),
        ('t', '\t'),
        ('v', '\u{b}'),
        ('\\', '\\'),
        ('\'', '\''),
        ('"', '"'),
        ('?', '?'),
    ];
    if let Some((_, value)) = SIMPLE.iter().find(|(key, _)| *key == escape) {
        return push_char(bytes, *value);
    }
    if escape == 'c' {
        return push_char(bytes, control(chars)?);
    }
    numeric(escape, chars, bytes)
}
fn control(chars: &mut Peekable<Chars<'_>>) -> Result<char> {
    let character = chars.next().ok_or("ANSI-C control escape is incomplete")?;
    if !character.is_ascii() {
        return Err("non-ASCII ANSI-C control escape is unsupported".into());
    }
    let byte = if character == '?' {
        127
    } else {
        (character as u8) & 31
    };
    Ok(char::from(byte))
}
fn numeric(escape: char, chars: &mut Peekable<Chars<'_>>, bytes: &mut Vec<u8>) -> Result<()> {
    let (radix, width, initial, unicode) = match escape {
        '0'..='7' => (8, 3, escape.to_digit(8), false),
        'x' => (16, 2, None, false),
        'u' => (16, 4, None, true),
        'U' => (16, 8, None, true),
        _ => return Err("unsupported ANSI-C escape; no literal argv was inferred".into()),
    };
    let value =
        digits(chars, radix, width, initial).ok_or("ANSI-C numeric escape has no digits")?;
    if unicode {
        let character =
            char::from_u32(value).ok_or_else(|| "invalid ANSI-C Unicode escape".to_owned())?;
        return push_char(bytes, character);
    }
    push_byte(bytes, (value & 255) as u8)
}
fn digits(
    chars: &mut Peekable<Chars<'_>>,
    radix: u32,
    width: usize,
    initial: Option<u32>,
) -> Option<u32> {
    let mut value = initial.unwrap_or(0);
    let mut count = usize::from(initial.is_some());
    let remaining = width - count;
    for _ in 0..remaining {
        let Some(digit) = chars.peek().and_then(|character| character.to_digit(radix)) else {
            break;
        };
        chars.next();
        value = value * radix + digit;
        count += 1;
    }
    (count > 0).then_some(value)
}
