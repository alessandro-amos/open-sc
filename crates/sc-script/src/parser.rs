//! Block parser, preprocessor and command registry.

use crate::ast::{Argument, Block, Command, Document, Flag, Value};
use crate::lexer::{Token, TokenKind, interpolate, tokenize};
use crate::{Error, Result};
use std::collections::BTreeMap;

const MAX_INCLUDE_DEPTH: usize = 16;

/// Arity constraints for a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    /// Minimum positional args.
    pub min_args: usize,
    /// Maximum positional args (`None` = unbounded).
    pub max_args: Option<usize>,
}

impl CommandSpec {
    /// Creates a spec.
    pub fn new(min_args: usize, max_args: Option<usize>) -> Self {
        CommandSpec { min_args, max_args }
    }
}

type HandlerFn = Box<dyn FnMut(&Command) -> Result<()>>;

struct Entry {
    spec: CommandSpec,
    handler: Option<HandlerFn>,
}

/// Registry of known commands with optional handlers.
#[derive(Default)]
pub struct CommandRegistry {
    entries: BTreeMap<String, Entry>,
}

impl CommandRegistry {
    /// Empty registry.
    pub fn new() -> Self {
        Self::default()
    }
    /// Registers a command without a handler.
    pub fn register(&mut self, name: &str, spec: CommandSpec) -> &mut Self {
        self.entries.insert(name.to_owned(), Entry { spec, handler: None });
        self
    }
    /// Registers a command with a handler.
    pub fn register_handler(
        &mut self,
        name: &str,
        spec: CommandSpec,
        handler: impl FnMut(&Command) -> Result<()> + 'static,
    ) -> &mut Self {
        self.entries.insert(
            name.to_owned(),
            Entry {
                spec,
                handler: Some(Box::new(handler)),
            },
        );
        self
    }
    /// Whether `name` is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }
    /// Checks name and arity.
    pub fn validate(&self, cmd: &Command) -> Result<()> {
        let e = self.entries.get(&cmd.name).ok_or_else(|| Error::UnknownCommand {
            line: cmd.line,
            name: cmd.name.clone(),
        })?;
        let n = cmd.args.len();
        if n < e.spec.min_args || e.spec.max_args.is_some_and(|m| n > m) {
            return Err(Error::parse(
                cmd.line,
                format!("wrong argument count for '{}': {n}", cmd.name),
            ));
        }
        Ok(())
    }
    /// Validates then invokes the handler (if any).
    pub fn dispatch(&mut self, cmd: &Command) -> Result<()> {
        self.validate(cmd)?;
        if let Some(e) = self.entries.get_mut(&cmd.name)
            && let Some(h) = e.handler.as_mut()
        {
            h(cmd)?;
        }
        Ok(())
    }
}

/// Executes every command in `doc` (depth first) against `reg`.
/// Blocks without a registered handler are traversed silently.
pub fn execute(doc: &Document, reg: &mut CommandRegistry) -> Result<()> {
    exec_block(&doc.block, reg)
}

fn exec_block(b: &Block, reg: &mut CommandRegistry) -> Result<()> {
    for c in &b.commands {
        if reg.contains(&c.name) {
            reg.dispatch(c)?;
        } else if c.block.is_none() {
            return Err(Error::UnknownCommand {
                line: c.line,
                name: c.name.clone(),
            });
        }
        if let Some(inner) = &c.block {
            exec_block(inner, reg)?;
        }
    }
    Ok(())
}

struct Cond {
    parent_active: bool,
    taken: bool,
    active: bool,
    seen_else: bool,
}

struct Frame {
    header: Option<Command>,
    commands: Vec<Command>,
}

struct Run<'a> {
    vars: &'a mut BTreeMap<String, Value>,
    registry: Option<&'a CommandRegistry>,
    resolver: &'a mut (dyn FnMut(&str) -> Result<String> + 'a),
    frames: Vec<Frame>,
    conds: Vec<Cond>,
}

fn split_lines(tokens: Vec<Token>) -> Vec<Vec<Token>> {
    let mut lines = Vec::new();
    let mut cur = Vec::new();
    for t in tokens {
        if matches!(t.kind, TokenKind::Newline) {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(t);
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Int(i) => *i != 0,
        Value::Hex(h) => *h != 0,
        Value::Float(f) => *f != 0.0,
        Value::Str(s) => !s.is_empty() && s != "false" && s != "0",
        Value::Word(s) => !s.is_empty(),
        _ => true,
    }
}

impl Run<'_> {
    fn active(&self) -> bool {
        self.conds.last().is_none_or(|c| c.active)
    }

    fn process(&mut self, src: &str, depth: usize) -> Result<()> {
        if depth > MAX_INCLUDE_DEPTH {
            return Err(Error::Include("include depth exceeded".into()));
        }
        let base_conds = self.conds.len();
        let base_frames = self.frames.len();
        for line in split_lines(tokenize(src)?) {
            self.line(line, depth)?;
        }
        if self.conds.len() != base_conds {
            return Err(Error::parse(0, "unterminated if"));
        }
        if self.frames.len() != base_frames {
            return Err(Error::parse(0, "unterminated define"));
        }
        Ok(())
    }

    fn lookup_truthy(&self, name: &str) -> bool {
        self.vars.get(name).is_some_and(truthy)
    }

    fn eval_cond(&self, tokens: &[Token], line: usize) -> Result<bool> {
        if tokens.len() != 1 {
            return Err(Error::parse(line, "condition needs exactly one operand"));
        }
        Ok(match &tokens[0].kind {
            TokenKind::Var(n) | TokenKind::Word(n) => self.lookup_truthy(n),
            TokenKind::Literal(v) => truthy(v),
            TokenKind::Quoted(s) => {
                let s = interpolate(s, &|n| self.vars.get(n).map(Value::to_text))?;
                truthy(&Value::Str(s))
            }
            _ => return Err(Error::parse(line, "invalid condition")),
        })
    }

    fn value_of(&self, tok: &Token) -> Result<Value> {
        match &tok.kind {
            TokenKind::Word(w) => Ok(Value::Word(w.clone())),
            TokenKind::Quoted(s) => Ok(Value::Str(interpolate(s, &|n| {
                self.vars.get(n).map(Value::to_text)
            })?)),
            TokenKind::Var(n) => self
                .vars
                .get(n)
                .cloned()
                .ok_or_else(|| Error::UndefinedVariable(n.clone())),
            TokenKind::Literal(v) => Ok(v.clone()),
            _ => Err(Error::parse(tok.line, "unexpected token")),
        }
    }

    fn convert(&self, tokens: &[Token]) -> Result<(Vec<Argument>, Vec<Flag>)> {
        let mut args = Vec::new();
        let mut flags = Vec::new();
        let mut i = 0;
        while i < tokens.len() {
            if let TokenKind::Flag(n) = &tokens[i].kind {
                let mut value = None;
                if let Some(next) = tokens.get(i + 1)
                    && !matches!(next.kind, TokenKind::Flag(_))
                {
                    value = Some(self.value_of(next)?);
                    i += 1;
                }
                flags.push(Flag {
                    name: n.clone(),
                    value,
                });
            } else {
                args.push(self.value_of(&tokens[i])?);
            }
            i += 1;
        }
        Ok((args, flags))
    }

    fn push(&mut self, cmd: Command) {
        if let Some(f) = self.frames.last_mut() {
            f.commands.push(cmd);
        }
    }

    fn set(&mut self, kind: &str, args: &[Argument], line: usize) -> Result<()> {
        let (Some(name), Some(val)) = (args.first().and_then(Value::as_str), args.get(1)) else {
            return Err(Error::parse(line, format!("{kind} needs a name and a value")));
        };
        if args.len() != 2 {
            return Err(Error::parse(line, format!("{kind} takes exactly 2 arguments")));
        }
        let bad = || Error::parse(line, format!("{kind}: incompatible value type {}", val.type_name()));
        let v = match kind {
            "seti" => Value::Int(match val {
                Value::Bool(b) => i64::from(*b),
                o => o.as_i64().ok_or_else(bad)?,
            }),
            "setf" => Value::Float(val.as_f64().ok_or_else(bad)?),
            "setb" => Value::Bool(val.as_bool().ok_or_else(bad)?),
            _ => Value::Str(val.to_text()),
        };
        self.vars.insert(name.to_owned(), v);
        Ok(())
    }

    fn line(&mut self, tokens: Vec<Token>, depth: usize) -> Result<()> {
        let lineno = tokens[0].line;
        let TokenKind::Word(name) = &tokens[0].kind else {
            return Err(Error::parse(lineno, "expected command name"));
        };
        let name = name.clone();
        let active = self.active();
        match name.as_str() {
            "if" | "ifNot" => {
                let mut cond = false;
                if active {
                    cond = self.eval_cond(&tokens[1..], lineno)?;
                    if name == "ifNot" {
                        cond = !cond;
                    }
                }
                self.conds.push(Cond {
                    parent_active: active,
                    taken: cond,
                    active: active && cond,
                    seen_else: false,
                });
                Ok(())
            }
            "else" => {
                let Some(c) = self.conds.last_mut() else {
                    return Err(Error::parse(lineno, "else without if"));
                };
                if c.seen_else {
                    return Err(Error::parse(lineno, "duplicate else"));
                }
                c.seen_else = true;
                c.active = c.parent_active && !c.taken;
                c.taken = true;
                Ok(())
            }
            "endif" => {
                if self.conds.pop().is_none() {
                    return Err(Error::parse(lineno, "endif without if"));
                }
                Ok(())
            }
            _ if !active => Ok(()),
            _ => {
                let (args, flags) = self.convert(&tokens[1..])?;
                match name.as_str() {
                    "seti" | "setf" | "setb" | "sets" => self.set(&name, &args, lineno),
                    "include" => {
                        let Some(path) = args.first().and_then(Value::as_str) else {
                            return Err(Error::parse(lineno, "include needs a path"));
                        };
                        let path = path.to_owned();
                        let text = (self.resolver)(&path)?;
                        self.process(&text, depth + 1)
                    }
                    "define" => {
                        if args.is_empty() {
                            return Err(Error::parse(lineno, "define needs a name"));
                        }
                        self.frames.push(Frame {
                            header: Some(Command {
                                name,
                                args,
                                flags,
                                line: lineno,
                                block: None,
                            }),
                            commands: Vec::new(),
                        });
                        Ok(())
                    }
                    "end" => {
                        if self.frames.len() <= 1 {
                            return Err(Error::parse(lineno, "end without define"));
                        }
                        let Some(frame) = self.frames.pop() else {
                            return Err(Error::parse(lineno, "end without define"));
                        };
                        let Some(mut cmd) = frame.header else {
                            return Err(Error::parse(lineno, "end without define"));
                        };
                        cmd.block = Some(Block {
                            commands: frame.commands,
                        });
                        self.push(cmd);
                        Ok(())
                    }
                    _ => {
                        let cmd = Command {
                            name,
                            args,
                            flags,
                            line: lineno,
                            block: None,
                        };
                        if let Some(r) = self.registry {
                            r.validate(&cmd)?;
                        }
                        self.push(cmd);
                        Ok(())
                    }
                }
            }
        }
    }

    fn finish(mut self) -> Result<Block> {
        if self.frames.len() != 1 {
            return Err(Error::parse(0, "unterminated define"));
        }
        if !self.conds.is_empty() {
            return Err(Error::parse(0, "unterminated if"));
        }
        Ok(Block {
            commands: self.frames.pop().map(|f| f.commands).unwrap_or_default(),
        })
    }
}

/// ArgScript parser with preprocessing (variables, conditionals, includes).
#[derive(Default)]
pub struct Parser {
    vars: BTreeMap<String, Value>,
    registry: Option<CommandRegistry>,
}

impl Parser {
    /// New parser without a registry (all commands accepted).
    pub fn new() -> Self {
        Self::default()
    }
    /// New parser validating commands against `registry`.
    pub fn with_registry(registry: CommandRegistry) -> Self {
        Parser {
            vars: BTreeMap::new(),
            registry: Some(registry),
        }
    }
    /// Predefines a variable.
    pub fn set_var(&mut self, name: &str, value: Value) {
        self.vars.insert(name.to_owned(), value);
    }
    /// Reads a variable.
    pub fn var(&self, name: &str) -> Option<&Value> {
        self.vars.get(name)
    }
    /// Returns the registry, if any.
    pub fn registry(&self) -> Option<&CommandRegistry> {
        self.registry.as_ref()
    }
    /// Parses `src`, resolving `include` via `resolver`.
    pub fn parse(
        &mut self,
        src: &str,
        resolver: &mut dyn FnMut(&str) -> Result<String>,
    ) -> Result<Document> {
        let mut run = Run {
            vars: &mut self.vars,
            registry: self.registry.as_ref(),
            resolver,
            frames: vec![Frame {
                header: None,
                commands: Vec::new(),
            }],
            conds: Vec::new(),
        };
        run.process(src, 0)?;
        let block = run.finish()?;
        Ok(Document {
            block,
            variables: self.vars.clone(),
        })
    }
    /// Parses `src`; any `include` fails.
    pub fn parse_str(&mut self, src: &str) -> Result<Document> {
        let mut r = |p: &str| -> Result<String> {
            Err(Error::Include(format!("no resolver for '{p}'")))
        };
        self.parse(src, &mut r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn parse(s: &str) -> Result<Document> {
        Parser::new().parse_str(s)
    }

    #[test]
    fn define_block() {
        let d = parse("define foo\n  bar 1 2\nend").unwrap();
        assert_eq!(d.block.commands.len(), 1);
        let c = &d.block.commands[0];
        assert_eq!(c.name, "define");
        assert_eq!(c.block.as_ref().unwrap().commands.len(), 1);
    }

    #[test]
    fn nested_defines() {
        let d = parse("define a\ndefine b\nx\nend\nend").unwrap();
        let outer = d.block.commands[0].block.as_ref().unwrap();
        assert_eq!(outer.commands[0].block.as_ref().unwrap().commands.len(), 1);
    }

    #[test]
    fn set_commands() {
        let d = parse("seti x 5\nsetf f 2\nsetb b 1\nsets s 5\nfoo $x").unwrap();
        assert_eq!(d.variables["x"], Value::Int(5));
        assert_eq!(d.variables["f"], Value::Float(2.0));
        assert_eq!(d.variables["b"], Value::Bool(true));
        assert_eq!(d.variables["s"], Value::Str("5".into()));
        assert_eq!(d.block.commands.len(), 1);
        assert_eq!(d.block.commands[0].args[0], Value::Int(5));
    }

    #[test]
    fn set_errors() {
        assert!(parse("seti x").is_err());
        assert!(parse("seti x \"a\"").is_err());
        assert!(parse("setb x 1 2").is_err());
    }

    #[test]
    fn if_else() {
        assert_eq!(parse("if true\nfoo\nendif").unwrap().block.commands.len(), 1);
        assert_eq!(parse("if false\nfoo\nendif").unwrap().block.commands.len(), 0);
        let d = parse("if false\na\nelse\nb\nendif").unwrap();
        assert_eq!(d.block.commands[0].name, "b");
    }

    #[test]
    fn if_not() {
        let d = parse("ifNot false\na\nelse\nb\nendif").unwrap();
        assert_eq!(d.block.commands.len(), 1);
        assert_eq!(d.block.commands[0].name, "a");
        assert_eq!(parse("ifNot true\na\nendif").unwrap().block.commands.len(), 0);
    }

    #[test]
    fn nested_inactive() {
        let d = parse("if false\nif true\nfoo\nelse\nbar\nendif\nendif").unwrap();
        assert!(d.block.commands.is_empty());
    }

    #[test]
    fn if_variable() {
        let d = parse("setb d true\nif $d\nfoo\nendif").unwrap();
        assert_eq!(d.block.commands.len(), 1);
        let d = parse("if $nope\nfoo\nendif").unwrap();
        assert!(d.block.commands.is_empty());
    }

    #[test]
    fn undefined_var_errors() {
        assert_eq!(
            parse("foo $zzz").unwrap_err(),
            Error::UndefinedVariable("zzz".into())
        );
    }

    #[test]
    fn structure_errors() {
        assert!(parse("define x\nfoo").is_err());
        assert!(parse("end").is_err());
        assert!(parse("endif").is_err());
        assert!(parse("else").is_err());
        assert!(parse("if true\nfoo").is_err());
        assert!(parse("if true\nelse\nelse\nendif").is_err());
        assert!(parse("define").is_err());
        assert!(parse("1 2 3").is_err());
    }

    #[test]
    fn includes() {
        let mut p = Parser::new();
        let mut r = |path: &str| -> Result<String> {
            if path == "a.txt" {
                Ok("seti q 7\ninc $q".to_owned())
            } else {
                Err(Error::Include("missing".into()))
            }
        };
        let d = p.parse("include a.txt\nafter", &mut r).unwrap();
        assert_eq!(d.block.commands.len(), 2);
        assert_eq!(d.block.commands[0].args[0], Value::Int(7));
        assert!(p.parse("include nope", &mut r).is_err());
    }

    #[test]
    fn include_recursion_limited() {
        let mut r = |_: &str| -> Result<String> { Ok("include a".to_owned()) };
        let e = Parser::new().parse("include a", &mut r).unwrap_err();
        assert!(matches!(e, Error::Include(_)));
    }

    #[test]
    fn include_without_resolver() {
        assert!(matches!(parse("include x").unwrap_err(), Error::Include(_)));
    }

    #[test]
    fn flags() {
        let d = parse("foo -n 3 -v").unwrap();
        let c = &d.block.commands[0];
        assert_eq!(c.flag("n").unwrap().value, Some(Value::Int(3)));
        assert_eq!(c.flag("v").unwrap().value, None);
    }

    #[test]
    fn interpolation_in_strings() {
        let d = parse("sets n bob\nfoo \"hi ${n}!\"").unwrap();
        assert_eq!(d.block.commands[0].args[0], Value::Str("hi bob!".into()));
    }

    #[test]
    fn predefined_vars() {
        let mut p = Parser::new();
        p.set_var("lvl", Value::Int(2));
        let d = p.parse_str("foo $lvl").unwrap();
        assert_eq!(d.block.commands[0].args[0], Value::Int(2));
        assert_eq!(p.var("lvl"), Some(&Value::Int(2)));
    }

    #[test]
    fn registry_validation() {
        let mut reg = CommandRegistry::new();
        reg.register("foo", CommandSpec::new(1, Some(2)));
        let mut p = Parser::with_registry(reg);
        assert!(p.parse_str("foo 1").is_ok());
        assert!(matches!(
            p.parse_str("bar 1").unwrap_err(),
            Error::UnknownCommand { .. }
        ));
        assert!(p.parse_str("foo").is_err());
        assert!(p.parse_str("foo 1 2 3").is_err());
        assert!(p.registry().is_some());
    }

    #[test]
    fn dispatch_and_execute() {
        let count = Rc::new(Cell::new(0u32));
        let c2 = Rc::clone(&count);
        let mut reg = CommandRegistry::new();
        reg.register_handler("foo", CommandSpec::new(0, None), move |_| {
            c2.set(c2.get() + 1);
            Ok(())
        });
        let d = parse("foo\ndefine a\nfoo 1\nend").unwrap();
        execute(&d, &mut reg).unwrap();
        assert_eq!(count.get(), 2);
    }

    #[test]
    fn execute_unknown_fails() {
        let mut reg = CommandRegistry::new();
        let d = parse("zap").unwrap();
        assert!(execute(&d, &mut reg).is_err());
    }

    #[test]
    fn handler_error_propagates() {
        let mut reg = CommandRegistry::new();
        reg.register_handler("foo", CommandSpec::new(0, None), |c| {
            Err(Error::parse(c.line, "boom"))
        });
        let d = parse("foo").unwrap();
        assert!(execute(&d, &mut reg).is_err());
    }

    #[test]
    fn empty_source() {
        assert!(parse("").unwrap().block.commands.is_empty());
        assert!(parse("# only comment\n").unwrap().block.commands.is_empty());
    }
}
