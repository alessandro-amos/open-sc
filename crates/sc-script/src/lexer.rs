//! ArgScript tokenizer.
//!
//! Literal syntax: `<a,b[,c[,d]]>` vectors, `@RRGGBB[AA]` colors,
//! `key:inst:type:group` (hex) keys, `0x..` hex, decimal ints/floats, `true`/`false`.

use crate::ast::{KeyLit, Value};
use crate::{Error, Result};

/// Token category.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    /// Bare word.
    Word(String),
    /// Quoted string with escapes resolved (interpolation not applied).
    Quoted(String),
    /// `-flag` name.
    Flag(String),
    /// `$name` reference.
    Var(String),
    /// Typed literal.
    Literal(Value),
    /// End of line.
    Newline,
}

/// A token with its source line.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    /// Kind.
    pub kind: TokenKind,
    /// 1-based line.
    pub line: usize,
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn continuation_len(chars: &[char], i: usize) -> Option<usize> {
    if chars[i] != '\\' {
        return None;
    }
    match (chars.get(i + 1), chars.get(i + 2)) {
        (Some('\n'), _) => Some(2),
        (Some('\r'), Some('\n')) => Some(3),
        _ => None,
    }
}

fn parse_key(s: &str) -> Option<KeyLit> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let p = |x: &str| u32::from_str_radix(x, 16).ok();
    Some(KeyLit {
        instance: p(parts[0])?,
        type_id: p(parts[1])?,
        group: p(parts[2])?,
    })
}

fn classify(w: &str) -> TokenKind {
    match w {
        "true" => return TokenKind::Literal(Value::Bool(true)),
        "false" => return TokenKind::Literal(Value::Bool(false)),
        _ => {}
    }
    if let Some(h) = w.strip_prefix("0x").or_else(|| w.strip_prefix("0X"))
        && !h.is_empty()
        && h.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(v) = u32::from_str_radix(h, 16)
    {
        return TokenKind::Literal(Value::Hex(v));
    }
    if let Some(rest) = w.strip_prefix("key:")
        && let Some(k) = parse_key(rest)
    {
        return TokenKind::Literal(Value::Key(k));
    }
    if let Ok(v) = w.parse::<i64>() {
        return TokenKind::Literal(Value::Int(v));
    }
    let floaty = w.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c))
        && w.chars().any(|c| c.is_ascii_digit());
    if floaty && let Ok(f) = w.parse::<f64>() {
        return TokenKind::Literal(Value::Float(f));
    }
    TokenKind::Word(w.to_owned())
}

/// Tokenizes `src`.
pub fn tokenize(src: &str) -> Result<Vec<Token>> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            out.push(Token {
                kind: TokenKind::Newline,
                line,
            });
            line += 1;
            i += 1;
            continue;
        }
        if let Some(n) = continuation_len(&chars, i) {
            i += n;
            line += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '#' || (c == '/' && chars.get(i + 1) == Some(&'/')) {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        match c {
            '"' => {
                let start = line;
                let mut j = i + 1;
                let mut s = String::new();
                loop {
                    let Some(&ch) = chars.get(j) else {
                        return Err(Error::lex(start, "unterminated string"));
                    };
                    j += 1;
                    match ch {
                        '"' => break,
                        '\\' => {
                            let Some(&e) = chars.get(j) else {
                                return Err(Error::lex(start, "unterminated string"));
                            };
                            j += 1;
                            s.push(match e {
                                'n' => '\n',
                                't' => '\t',
                                'r' => '\r',
                                '0' => '\0',
                                '\\' => '\\',
                                '"' => '"',
                                o => return Err(Error::lex(line, format!("bad escape \\{o}"))),
                            });
                        }
                        '\n' => {
                            line += 1;
                            s.push('\n');
                        }
                        o => s.push(o),
                    }
                }
                out.push(Token {
                    kind: TokenKind::Quoted(s),
                    line: start,
                });
                i = j;
            }
            '<' => {
                let mut j = i + 1;
                let mut body = String::new();
                while j < chars.len() && chars[j] != '>' && chars[j] != '\n' {
                    body.push(chars[j]);
                    j += 1;
                }
                if chars.get(j) != Some(&'>') {
                    return Err(Error::lex(line, "unterminated vector literal"));
                }
                let mut comps = Vec::new();
                for part in body.split(',') {
                    let v: f32 = part
                        .trim()
                        .parse()
                        .map_err(|_| Error::lex(line, "bad vector component"))?;
                    comps.push(v);
                }
                let v = match comps.as_slice() {
                    [a, b] => Value::Vec2([*a, *b]),
                    [a, b, c] => Value::Vec3([*a, *b, *c]),
                    [a, b, c, d] => Value::Vec4([*a, *b, *c, *d]),
                    _ => return Err(Error::lex(line, "vector needs 2 to 4 components")),
                };
                out.push(Token {
                    kind: TokenKind::Literal(v),
                    line,
                });
                i = j + 1;
            }
            '@' => {
                let mut j = i + 1;
                let mut hex = String::new();
                while j < chars.len() && chars[j].is_ascii_hexdigit() {
                    hex.push(chars[j]);
                    j += 1;
                }
                let packed = match hex.len() {
                    6 => u32::from_str_radix(&hex, 16).map(|v| (v << 8) | 0xFF),
                    8 => u32::from_str_radix(&hex, 16),
                    _ => return Err(Error::lex(line, "color needs 6 or 8 hex digits")),
                }
                .map_err(|_| Error::lex(line, "bad color"))?;
                out.push(Token {
                    kind: TokenKind::Literal(Value::Color(packed)),
                    line,
                });
                i = j;
            }
            '$' => {
                let mut j = i + 1;
                let mut name = String::new();
                while j < chars.len() && is_ident(chars[j]) {
                    name.push(chars[j]);
                    j += 1;
                }
                if name.is_empty() {
                    return Err(Error::lex(line, "empty variable name"));
                }
                out.push(Token {
                    kind: TokenKind::Var(name),
                    line,
                });
                i = j;
            }
            '-' if chars.get(i + 1).is_some_and(|n| n.is_alphabetic()) => {
                let mut j = i + 1;
                let mut name = String::new();
                while j < chars.len() && (is_ident(chars[j]) || chars[j] == '-') {
                    name.push(chars[j]);
                    j += 1;
                }
                out.push(Token {
                    kind: TokenKind::Flag(name),
                    line,
                });
                i = j;
            }
            _ => {
                let mut j = i;
                let mut w = String::new();
                while j < chars.len() && !chars[j].is_whitespace() {
                    w.push(chars[j]);
                    j += 1;
                }
                out.push(Token {
                    kind: classify(&w),
                    line,
                });
                i = j;
            }
        }
    }
    Ok(out)
}

fn resolve(name: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String> {
    lookup(name).ok_or_else(|| Error::UndefinedVariable(name.to_owned()))
}

/// Expands `$name`, `${name}` and `$$` inside a string.
pub fn interpolate(s: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match it.peek().copied() {
            Some('$') => {
                it.next();
                out.push('$');
            }
            Some('{') => {
                it.next();
                let mut name = String::new();
                let mut closed = false;
                for ch in it.by_ref() {
                    if ch == '}' {
                        closed = true;
                        break;
                    }
                    name.push(ch);
                }
                if !closed {
                    return Err(Error::lex(0, "unterminated ${...}"));
                }
                out.push_str(&resolve(&name, lookup)?);
            }
            Some(ch) if is_ident(ch) => {
                let mut name = String::new();
                while let Some(&ch) = it.peek() {
                    if is_ident(ch) {
                        name.push(ch);
                        it.next();
                    } else {
                        break;
                    }
                }
                out.push_str(&resolve(&name, lookup)?);
            }
            _ => out.push('$'),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(s: &str) -> Vec<TokenKind> {
        tokenize(s).unwrap().into_iter().map(|t| t.kind).collect()
    }
    fn lit(v: Value) -> TokenKind {
        TokenKind::Literal(v)
    }

    #[test]
    fn basic_literals() {
        assert_eq!(
            kinds("foo 1 0x10 2.5 true"),
            vec![
                TokenKind::Word("foo".into()),
                lit(Value::Int(1)),
                lit(Value::Hex(16)),
                lit(Value::Float(2.5)),
                lit(Value::Bool(true)),
            ]
        );
    }

    #[test]
    fn comments() {
        assert_eq!(
            kinds("a # c\nb // d\n"),
            vec![
                TokenKind::Word("a".into()),
                TokenKind::Newline,
                TokenKind::Word("b".into()),
                TokenKind::Newline
            ]
        );
    }

    #[test]
    fn continuation() {
        let t = tokenize("a \\\n b").unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].line, 2);
    }

    #[test]
    fn quoted_escapes() {
        assert_eq!(
            kinds("\"a\\n\\\"b\""),
            vec![TokenKind::Quoted("a\n\"b".into())]
        );
    }

    #[test]
    fn quoted_errors() {
        assert!(tokenize("\"abc").is_err());
        assert!(tokenize("\"a\\q\"").is_err());
    }

    #[test]
    fn vectors() {
        assert_eq!(kinds("<1, 2>"), vec![lit(Value::Vec2([1.0, 2.0]))]);
        assert_eq!(
            kinds("<1,2,3,4>"),
            vec![lit(Value::Vec4([1.0, 2.0, 3.0, 4.0]))]
        );
        assert!(tokenize("<1>").is_err());
        assert!(tokenize("<1,2").is_err());
        assert!(tokenize("<a,b>").is_err());
    }

    #[test]
    fn colors() {
        assert_eq!(kinds("@ff0000"), vec![lit(Value::Color(0xFF0000FF))]);
        assert_eq!(kinds("@11223344"), vec![lit(Value::Color(0x11223344))]);
        assert!(tokenize("@12").is_err());
    }

    #[test]
    fn keys() {
        assert_eq!(
            kinds("key:a:b:c"),
            vec![lit(Value::Key(KeyLit {
                instance: 0xa,
                type_id: 0xb,
                group: 0xc
            }))]
        );
        assert_eq!(kinds("key:zz")[0], TokenKind::Word("key:zz".into()));
    }

    #[test]
    fn flags_and_negatives() {
        assert_eq!(kinds("-opt"), vec![TokenKind::Flag("opt".into())]);
        assert_eq!(kinds("-5"), vec![lit(Value::Int(-5))]);
    }

    #[test]
    fn variables() {
        assert_eq!(kinds("$x"), vec![TokenKind::Var("x".into())]);
        assert!(tokenize("$ ").is_err());
    }

    #[test]
    fn bare_words_not_numbers() {
        assert_eq!(kinds("inf"), vec![TokenKind::Word("inf".into())]);
        assert_eq!(kinds("1e3"), vec![lit(Value::Float(1000.0))]);
    }

    #[test]
    fn interpolation() {
        let look = |n: &str| (n == "a").then(|| "X".to_owned());
        assert_eq!(interpolate("$a-${a}-$$", &look).unwrap(), "X-X-$");
        assert_eq!(interpolate("cost $ 5", &look).unwrap(), "cost $ 5");
        assert!(interpolate("$b", &look).is_err());
        assert!(interpolate("${a", &look).is_err());
    }

    #[test]
    fn empty_input() {
        assert!(tokenize("").unwrap().is_empty());
    }
}
