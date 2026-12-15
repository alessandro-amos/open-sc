//! ArgScript syntax tree.

use sc_kernel::key::ResourceKey;
use std::collections::BTreeMap;

/// A key literal (`key:inst:type:group`, hex).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyLit {
    /// Instance id.
    pub instance: u32,
    /// Type id.
    pub type_id: u32,
    /// Group id.
    pub group: u32,
}

impl KeyLit {
    /// Converts to a kernel [`ResourceKey`].
    pub fn to_resource_key(self) -> ResourceKey {
        ResourceKey::new(self.instance, self.type_id, self.group)
    }
}

/// A typed script value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Decimal integer.
    Int(i64),
    /// Hexadecimal integer.
    Hex(u32),
    /// Floating point.
    Float(f64),
    /// Boolean.
    Bool(bool),
    /// Quoted string.
    Str(String),
    /// Bare word.
    Word(String),
    /// Two-component vector.
    Vec2([f32; 2]),
    /// Three-component vector.
    Vec3([f32; 3]),
    /// Four-component vector.
    Vec4([f32; 4]),
    /// RGBA color packed as 0xRRGGBBAA.
    Color(u32),
    /// Resource key.
    Key(KeyLit),
}

/// A positional argument.
pub type Argument = Value;

impl Value {
    /// Short type name.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Int(_) => "int",
            Value::Hex(_) => "hex",
            Value::Float(_) => "float",
            Value::Bool(_) => "bool",
            Value::Str(_) => "string",
            Value::Word(_) => "word",
            Value::Vec2(_) => "vec2",
            Value::Vec3(_) => "vec3",
            Value::Vec4(_) => "vec4",
            Value::Color(_) => "color",
            Value::Key(_) => "key",
        }
    }
    /// String or word content.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::Word(s) => Some(s),
            _ => None,
        }
    }
    /// Integer view (floats truncate).
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Hex(h) => Some(i64::from(*h)),
            Value::Float(f) => Some(*f as i64),
            _ => None,
        }
    }
    /// Float view.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Hex(h) => Some(f64::from(*h)),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
    /// Boolean view (non-zero integers are true).
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            Value::Int(i) => Some(*i != 0),
            _ => None,
        }
    }
    /// Textual form used for `$var` interpolation.
    pub fn to_text(&self) -> String {
        match self {
            Value::Int(i) => i.to_string(),
            Value::Hex(h) => format!("0x{h:x}"),
            Value::Float(f) => f.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Str(s) | Value::Word(s) => s.clone(),
            Value::Vec2(v) => format!("<{},{}>", v[0], v[1]),
            Value::Vec3(v) => format!("<{},{},{}>", v[0], v[1], v[2]),
            Value::Vec4(v) => format!("<{},{},{},{}>", v[0], v[1], v[2], v[3]),
            Value::Color(c) => format!("@{c:08x}"),
            Value::Key(k) => format!("key:{:x}:{:x}:{:x}", k.instance, k.type_id, k.group),
        }
    }
}

/// A `-flag [value]` option.
#[derive(Debug, Clone, PartialEq)]
pub struct Flag {
    /// Flag name without the dash.
    pub name: String,
    /// Optional value.
    pub value: Option<Value>,
}

/// One command line, optionally owning a block (`define ... end`).
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    /// Command name.
    pub name: String,
    /// Positional arguments.
    pub args: Vec<Argument>,
    /// Flags.
    pub flags: Vec<Flag>,
    /// 1-based source line.
    pub line: usize,
    /// Nested block, if any.
    pub block: Option<Block>,
}

impl Command {
    /// Creates an empty command.
    pub fn new(name: &str, line: usize) -> Self {
        Command {
            name: name.to_owned(),
            args: Vec::new(),
            flags: Vec::new(),
            line,
            block: None,
        }
    }
    /// Positional argument `i`.
    pub fn arg(&self, i: usize) -> Option<&Argument> {
        self.args.get(i)
    }
    /// Positional argument `i` as text.
    pub fn arg_str(&self, i: usize) -> Option<&str> {
        self.args.get(i).and_then(Value::as_str)
    }
    /// Finds a flag.
    pub fn flag(&self, name: &str) -> Option<&Flag> {
        self.flags.iter().find(|f| f.name == name)
    }
    /// Whether a flag is present.
    pub fn has_flag(&self, name: &str) -> bool {
        self.flag(name).is_some()
    }
}

/// A sequence of commands.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Block {
    /// Commands in order.
    pub commands: Vec<Command>,
}

/// A parsed script.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document {
    /// Top-level block.
    pub block: Block,
    /// Variables after preprocessing.
    pub variables: BTreeMap<String, Value>,
}

impl Document {
    /// Top-level commands with the given name.
    pub fn find(&self, name: &str) -> Vec<&Command> {
        self.block.commands.iter().filter(|c| c.name == name).collect()
    }
    /// Top-level `define` blocks.
    pub fn defines(&self) -> Vec<&Command> {
        self.find("define")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_views() {
        assert_eq!(Value::Hex(16).as_i64(), Some(16));
        assert_eq!(Value::Float(2.9).as_i64(), Some(2));
        assert_eq!(Value::Int(3).as_f64(), Some(3.0));
        assert_eq!(Value::Int(0).as_bool(), Some(false));
        assert_eq!(Value::Str("a".into()).as_i64(), None);
        assert_eq!(Value::Word("w".into()).as_str(), Some("w"));
    }

    #[test]
    fn value_text() {
        assert_eq!(Value::Hex(255).to_text(), "0xff");
        assert_eq!(Value::Vec2([1.0, 2.5]).to_text(), "<1,2.5>");
        assert_eq!(Value::Color(0xFF0000FF).to_text(), "@ff0000ff");
        assert_eq!(Value::Int(-4).type_name(), "int");
    }

    #[test]
    fn key_conversion() {
        let k = KeyLit {
            instance: 1,
            type_id: 2,
            group: 3,
        };
        let r = k.to_resource_key();
        assert_eq!((r.instance, r.type_id, r.group), (1, 2, 3));
    }

    #[test]
    fn command_helpers() {
        let mut c = Command::new("foo", 4);
        c.args.push(Value::Word("x".into()));
        c.flags.push(Flag {
            name: "v".into(),
            value: None,
        });
        assert_eq!(c.arg_str(0), Some("x"));
        assert!(c.has_flag("v"));
        assert!(!c.has_flag("q"));
        assert!(c.arg(1).is_none());
    }

    #[test]
    fn document_find() {
        let mut d = Document::default();
        d.block.commands.push(Command::new("define", 1));
        d.block.commands.push(Command::new("other", 2));
        assert_eq!(d.defines().len(), 1);
        assert_eq!(d.find("other").len(), 1);
    }
}
