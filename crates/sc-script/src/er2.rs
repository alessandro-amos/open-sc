//! GlassBox ER2 rule-link expression and clause parser/evaluator.
//!
//! A rule set is a list of clauses separated by `;` or newlines. A clause is
//! `[target =] expr [if guard]`. Expressions support numbers, dotted
//! identifiers, calls, unary `- !`, and binary `* / % + - < <= > >= == != && ||`.

use crate::{Error, Result};
use std::collections::BTreeMap;

fn err<T>(m: impl Into<String>) -> Result<T> {
    Err(Error::Er2(m.into()))
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    /// Negation.
    Neg,
    /// Logical not.
    Not,
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `&&`
    And,
    /// `||`
    Or,
}

/// Expression tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Number.
    Num(f64),
    /// Variable.
    Var(String),
    /// Unary operation.
    Unary(UnOp, Box<Expr>),
    /// Binary operation.
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// Function call.
    Call(String, Vec<Expr>),
}

fn b2f(b: bool) -> f64 {
    if b { 1.0 } else { 0.0 }
}

impl Expr {
    /// Evaluates against `env`. Booleans are 1.0 / 0.0.
    pub fn eval(&self, env: &BTreeMap<String, f64>) -> Result<f64> {
        match self {
            Expr::Num(n) => Ok(*n),
            Expr::Var(v) => env
                .get(v)
                .copied()
                .ok_or_else(|| Error::Er2(format!("undefined variable '{v}'"))),
            Expr::Unary(op, e) => {
                let v = e.eval(env)?;
                Ok(match op {
                    UnOp::Neg => -v,
                    UnOp::Not => b2f(v == 0.0),
                })
            }
            Expr::Binary(op, l, r) => {
                let a = l.eval(env)?;
                match op {
                    BinOp::And => {
                        if a == 0.0 {
                            return Ok(0.0);
                        }
                        Ok(b2f(r.eval(env)? != 0.0))
                    }
                    BinOp::Or => {
                        if a != 0.0 {
                            return Ok(1.0);
                        }
                        Ok(b2f(r.eval(env)? != 0.0))
                    }
                    _ => {
                        let b = r.eval(env)?;
                        arith(*op, a, b)
                    }
                }
            }
            Expr::Call(name, args) => call(name, args, env),
        }
    }
}

fn arith(op: BinOp, a: f64, b: f64) -> Result<f64> {
    Ok(match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div => {
            if b == 0.0 {
                return err("division by zero");
            }
            a / b
        }
        BinOp::Rem => {
            if b == 0.0 {
                return err("remainder by zero");
            }
            a % b
        }
        BinOp::Lt => b2f(a < b),
        BinOp::Le => b2f(a <= b),
        BinOp::Gt => b2f(a > b),
        BinOp::Ge => b2f(a >= b),
        BinOp::Eq => b2f(a == b),
        BinOp::Ne => b2f(a != b),
        BinOp::And | BinOp::Or => return err("logical operator in arithmetic"),
    })
}

fn call(name: &str, args: &[Expr], env: &BTreeMap<String, f64>) -> Result<f64> {
    if name == "if" {
        if args.len() != 3 {
            return err("if() takes 3 arguments");
        }
        return if args[0].eval(env)? != 0.0 {
            args[1].eval(env)
        } else {
            args[2].eval(env)
        };
    }
    let mut vals = Vec::with_capacity(args.len());
    for a in args {
        vals.push(a.eval(env)?);
    }
    match (name, vals.as_slice()) {
        ("abs", [x]) => Ok(x.abs()),
        ("floor", [x]) => Ok(x.floor()),
        ("ceil", [x]) => Ok(x.ceil()),
        ("sqrt", [x]) => {
            if *x < 0.0 {
                err("sqrt of negative")
            } else {
                Ok(x.sqrt())
            }
        }
        ("min", [first, rest @ ..]) if !rest.is_empty() => {
            Ok(rest.iter().fold(*first, |a, b| a.min(*b)))
        }
        ("max", [first, rest @ ..]) if !rest.is_empty() => {
            Ok(rest.iter().fold(*first, |a, b| a.max(*b)))
        }
        ("clamp", [x, lo, hi]) => {
            if lo > hi || lo.is_nan() || hi.is_nan() {
                err("clamp bounds invalid")
            } else {
                Ok(x.clamp(*lo, *hi))
            }
        }
        ("abs" | "floor" | "ceil" | "sqrt" | "min" | "max" | "clamp", _) => {
            err(format!("wrong argument count for {name}()"))
        }
        _ => err(format!("unknown function '{name}'")),
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Op(&'static str),
    LParen,
    RParen,
    Comma,
    Semi,
    Assign,
}

fn lex(src: &str) -> Result<Vec<Tok>> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let two: String = chars[i..chars.len().min(i + 2)].iter().collect();
        let two_op = ["&&", "||", "==", "!=", "<=", ">="]
            .iter()
            .find(|o| **o == two)
            .copied();
        if let Some(o) = two_op {
            out.push(Tok::Op(o));
            i += 2;
            continue;
        }
        match c {
            '\n' | ';' => {
                out.push(Tok::Semi);
                i += 1;
            }
            c if c.is_whitespace() => i += 1,
            '(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            ',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            '=' => {
                out.push(Tok::Assign);
                i += 1;
            }
            '+' | '-' | '*' | '/' | '%' | '<' | '>' | '!' => {
                let s = match c {
                    '+' => "+",
                    '-' => "-",
                    '*' => "*",
                    '/' => "/",
                    '%' => "%",
                    '<' => "<",
                    '>' => ">",
                    _ => "!",
                };
                out.push(Tok::Op(s));
                i += 1;
            }
            c if c.is_ascii_digit() || c == '.' => {
                let mut s = String::new();
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    s.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                    let signed = matches!(chars.get(i + 1), Some('+' | '-'));
                    let dpos = if signed { i + 2 } else { i + 1 };
                    if chars.get(dpos).is_some_and(char::is_ascii_digit) {
                        s.extend(&chars[i..dpos]);
                        i = dpos;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            s.push(chars[i]);
                            i += 1;
                        }
                    }
                }
                let n: f64 = s.parse().map_err(|_| Error::Er2(format!("bad number '{s}'")))?;
                out.push(Tok::Num(n));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let mut s = String::new();
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '.')
                {
                    s.push(chars[i]);
                    i += 1;
                }
                out.push(Tok::Ident(s));
            }
            o => return err(format!("unexpected character '{o}'")),
        }
    }
    Ok(out)
}

fn binop(s: &str) -> Option<(BinOp, u8)> {
    Some(match s {
        "||" => (BinOp::Or, 1),
        "&&" => (BinOp::And, 2),
        "==" => (BinOp::Eq, 3),
        "!=" => (BinOp::Ne, 3),
        "<" => (BinOp::Lt, 4),
        "<=" => (BinOp::Le, 4),
        ">" => (BinOp::Gt, 4),
        ">=" => (BinOp::Ge, 4),
        "+" => (BinOp::Add, 5),
        "-" => (BinOp::Sub, 5),
        "*" => (BinOp::Mul, 6),
        "/" => (BinOp::Div, 6),
        "%" => (BinOp::Rem, 6),
        _ => return None,
    })
}

struct P {
    toks: Vec<Tok>,
    pos: usize,
}

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn peek_at(&self, n: usize) -> Option<&Tok> {
        self.toks.get(self.pos + n)
    }

    fn expr(&mut self, min: u8) -> Result<Expr> {
        let mut lhs = self.unary()?;
        while let Some(Tok::Op(s)) = self.peek() {
            let Some((op, prec)) = binop(s) else {
                break;
            };
            if prec < min {
                break;
            }
            self.pos += 1;
            let rhs = self.expr(prec + 1)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Expr> {
        match self.peek() {
            Some(Tok::Op("-")) => {
                self.pos += 1;
                Ok(Expr::Unary(UnOp::Neg, Box::new(self.unary()?)))
            }
            Some(Tok::Op("!")) => {
                self.pos += 1;
                Ok(Expr::Unary(UnOp::Not, Box::new(self.unary()?)))
            }
            _ => self.primary(),
        }
    }

    fn primary(&mut self) -> Result<Expr> {
        let Some(t) = self.peek().cloned() else {
            return err("unexpected end of expression");
        };
        self.pos += 1;
        match t {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::Ident(name) => {
                if self.peek() != Some(&Tok::LParen) {
                    return Ok(Expr::Var(name));
                }
                self.pos += 1;
                let mut args = Vec::new();
                if self.peek() == Some(&Tok::RParen) {
                    self.pos += 1;
                    return Ok(Expr::Call(name, args));
                }
                loop {
                    args.push(self.expr(0)?);
                    match self.peek() {
                        Some(Tok::Comma) => self.pos += 1,
                        Some(Tok::RParen) => {
                            self.pos += 1;
                            break;
                        }
                        _ => return err("expected ',' or ')' in call"),
                    }
                }
                Ok(Expr::Call(name, args))
            }
            Tok::LParen => {
                let e = self.expr(0)?;
                if self.peek() != Some(&Tok::RParen) {
                    return err("expected ')'");
                }
                self.pos += 1;
                Ok(e)
            }
            other => err(format!("unexpected token {other:?}")),
        }
    }
}

/// Parses a single expression, requiring all input to be consumed.
pub fn parse_expr(src: &str) -> Result<Expr> {
    let mut p = P {
        toks: lex(src)?,
        pos: 0,
    };
    let e = p.expr(0)?;
    if p.pos != p.toks.len() {
        return err("trailing tokens after expression");
    }
    Ok(e)
}

/// One rule-link clause.
#[derive(Debug, Clone, PartialEq)]
pub struct Clause {
    /// Assignment target, if any.
    pub target: Option<String>,
    /// Value expression.
    pub expr: Expr,
    /// Optional guard; the clause is skipped when it evaluates to zero.
    pub guard: Option<Expr>,
}

/// An ordered list of clauses.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RuleSet {
    /// Clauses in order.
    pub clauses: Vec<Clause>,
}

impl RuleSet {
    /// Parses rule text.
    pub fn parse(src: &str) -> Result<RuleSet> {
        let mut p = P {
            toks: lex(src)?,
            pos: 0,
        };
        let mut clauses = Vec::new();
        while p.pos < p.toks.len() {
            if p.peek() == Some(&Tok::Semi) {
                p.pos += 1;
                continue;
            }
            let mut target = None;
            if let (Some(Tok::Ident(n)), Some(Tok::Assign)) = (p.peek(), p.peek_at(1)) {
                target = Some(n.clone());
                p.pos += 2;
            }
            let expr = p.expr(0)?;
            let mut guard = None;
            if matches!(p.peek(), Some(Tok::Ident(k)) if k == "if") {
                p.pos += 1;
                guard = Some(p.expr(0)?);
            }
            match p.peek() {
                None => {}
                Some(Tok::Semi) => p.pos += 1,
                Some(t) => return err(format!("unexpected token {t:?} after clause")),
            }
            clauses.push(Clause {
                target,
                expr,
                guard,
            });
        }
        Ok(RuleSet { clauses })
    }

    /// Evaluates all clauses in order, writing targets into `env`.
    /// Returns the value of the last clause that ran.
    pub fn evaluate(&self, env: &mut BTreeMap<String, f64>) -> Result<Option<f64>> {
        let mut last = None;
        for c in &self.clauses {
            if let Some(g) = &c.guard
                && g.eval(env)? == 0.0
            {
                continue;
            }
            let v = c.expr.eval(env)?;
            if let Some(t) = &c.target {
                env.insert(t.clone(), v);
            }
            last = Some(v);
        }
        Ok(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(s: &str) -> Result<f64> {
        parse_expr(s)?.eval(&BTreeMap::new())
    }

    #[test]
    fn precedence() {
        assert_eq!(ev("1+2*3").unwrap(), 7.0);
        assert_eq!(ev("(1+2)*3").unwrap(), 9.0);
        assert_eq!(ev("10-4-3").unwrap(), 3.0);
        assert_eq!(ev("7%4").unwrap(), 3.0);
    }

    #[test]
    fn unary_ops() {
        assert_eq!(ev("-3+5").unwrap(), 2.0);
        assert_eq!(ev("!0").unwrap(), 1.0);
        assert_eq!(ev("!!5").unwrap(), 1.0);
        assert_eq!(ev("--2").unwrap(), 2.0);
    }

    #[test]
    fn comparisons_and_logic() {
        assert_eq!(ev("1<2").unwrap(), 1.0);
        assert_eq!(ev("2<=1").unwrap(), 0.0);
        assert_eq!(ev("2==2 && 3!=4").unwrap(), 1.0);
        assert_eq!(ev("0 || 0").unwrap(), 0.0);
        assert_eq!(ev("1 || 1/0").unwrap(), 1.0);
        assert_eq!(ev("0 && 1/0").unwrap(), 0.0);
        assert_eq!(ev("1 < 2 == 1").unwrap(), 1.0);
    }

    #[test]
    fn functions() {
        assert_eq!(ev("abs(-2)").unwrap(), 2.0);
        assert_eq!(ev("min(3,1,2)").unwrap(), 1.0);
        assert_eq!(ev("max(3,1,2)").unwrap(), 3.0);
        assert_eq!(ev("clamp(9,0,5)").unwrap(), 5.0);
        assert_eq!(ev("floor(2.7)+ceil(2.1)").unwrap(), 5.0);
        assert_eq!(ev("sqrt(16)").unwrap(), 4.0);
        assert_eq!(ev("if(1,10,1/0)").unwrap(), 10.0);
    }

    #[test]
    fn function_errors() {
        assert!(ev("sqrt(-1)").is_err());
        assert!(ev("min(1)").is_err());
        assert!(ev("clamp(1,5,0)").is_err());
        assert!(ev("nope(1)").is_err());
        assert!(ev("abs(1,2)").is_err());
        assert!(ev("if(1,2)").is_err());
    }

    #[test]
    fn numbers() {
        assert_eq!(ev("1e2").unwrap(), 100.0);
        assert_eq!(ev("2.5e-1").unwrap(), 0.25);
        assert_eq!(ev(".5").unwrap(), 0.5);
        assert!(ev("1.2.3").is_err());
    }

    #[test]
    fn math_errors() {
        assert!(ev("1/0").is_err());
        assert!(ev("1%0").is_err());
    }

    #[test]
    fn syntax_errors() {
        assert!(parse_expr("").is_err());
        assert!(parse_expr("1 2").is_err());
        assert!(parse_expr("(1").is_err());
        assert!(parse_expr("1 +").is_err());
        assert!(parse_expr("f(1").is_err());
        assert!(parse_expr("1 $ 2").is_err());
    }

    #[test]
    fn variables() {
        let mut env = BTreeMap::new();
        env.insert("a.b".to_owned(), 4.0);
        assert_eq!(parse_expr("a.b*2").unwrap().eval(&env).unwrap(), 8.0);
        assert!(parse_expr("zz").unwrap().eval(&env).is_err());
    }

    #[test]
    fn rules_assign_chain() {
        let rs = RuleSet::parse("x = a + 1; y = x * 2").unwrap();
        let mut env = BTreeMap::new();
        env.insert("a".to_owned(), 1.0);
        assert_eq!(rs.evaluate(&mut env).unwrap(), Some(4.0));
        assert_eq!(env["x"], 2.0);
        assert_eq!(env["y"], 4.0);
    }

    #[test]
    fn rules_guard() {
        let rs = RuleSet::parse("x = 5 if a > 0").unwrap();
        let mut env = BTreeMap::new();
        env.insert("a".to_owned(), 0.0);
        assert_eq!(rs.evaluate(&mut env).unwrap(), None);
        assert!(!env.contains_key("x"));
        env.insert("a".to_owned(), 1.0);
        rs.evaluate(&mut env).unwrap();
        assert_eq!(env["x"], 5.0);
    }

    #[test]
    fn rules_newlines_and_empty() {
        let rs = RuleSet::parse("a = 1\n\n b = a + 1\n;;").unwrap();
        assert_eq!(rs.clauses.len(), 2);
        assert_eq!(rs.clauses[0].target.as_deref(), Some("a"));
        assert!(RuleSet::parse("").unwrap().clauses.is_empty());
        let mut env = BTreeMap::new();
        assert_eq!(RuleSet::default().evaluate(&mut env).unwrap(), None);
    }

    #[test]
    fn rules_bare_condition() {
        let rs = RuleSet::parse("a > 1").unwrap();
        assert!(rs.clauses[0].target.is_none());
        let mut env = BTreeMap::new();
        env.insert("a".to_owned(), 2.0);
        assert_eq!(rs.evaluate(&mut env).unwrap(), Some(1.0));
    }

    #[test]
    fn rules_errors() {
        assert!(RuleSet::parse("x = ").is_err());
        assert!(RuleSet::parse("1 2").is_err());
        assert!(RuleSet::parse("x = 1 if").is_err());
    }

    #[test]
    fn eq_does_not_confuse_assign() {
        let rs = RuleSet::parse("ok = a == 1").unwrap();
        let mut env = BTreeMap::new();
        env.insert("a".to_owned(), 1.0);
        rs.evaluate(&mut env).unwrap();
        assert_eq!(env["ok"], 1.0);
    }
}
