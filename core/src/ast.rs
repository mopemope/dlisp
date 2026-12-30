use crate::sequence::Sequence;
use dlisp_runtime::gc::Root;
use imbl::HashMap;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// A user function definition: `(name, params, rest_param, body)`.
pub type FuncDef = (String, Vec<String>, Option<String>, Vec<Value>);

#[derive(Debug, Clone)]
#[allow(clippy::mutable_key_type)]
#[allow(unpredictable_function_pointer_comparisons)]
pub enum Value {
    Integer(i64),
    Float(f64),
    Bool(bool),
    Symbol(String),
    Keyword(String),
    String(String),
    Error(Box<Value>),
    NativeFunc(fn(&[Value]) -> futures::future::LocalBoxFuture<'static, Result<Value, String>>),
    UserFunc {
        args: Vec<String>,
        rest_param: Option<String>,
        body: Vec<Value>,
        jit_code: Option<usize>,
        env: Option<Rc<RefCell<crate::environment::Environment>>>,
    },
    Macro {
        args: Vec<String>,
        rest_param: Option<String>,
        body: Vec<Value>,
    },
    List(Sequence),
    Vector(Sequence),
    /// Unevaluated pairs in source order, including duplicate keys.
    MapLiteral(Vec<(Value, Value)>),
    Map(HashMap<Value, Value>),
    Set(imbl::HashSet<Value>),
    /// Handle to a runtime channel (address of its GC-allocated state).
    Channel(Root),
    Compiled(CompiledClosure),
    /// A private one-binding scope, traced like the environment of a closure.
    LocalCell(LocalCell),
    /// Handle to a runtime atom (address of its GC-allocated state).
    Atom(Root),
    Ref(Root),
    Task(Root),
    Nil,
}

#[derive(Clone)]
pub struct LocalCell(pub(crate) Rc<RefCell<crate::environment::Environment>>);

impl LocalCell {
    pub(crate) fn new(initial: Value) -> Self {
        let mut scope = crate::environment::Environment::new(None);
        scope.set("value".into(), initial);
        Self(Rc::new(RefCell::new(scope)))
    }

    pub(crate) fn read(&self) -> Value {
        self.0.borrow().values["value"].clone()
    }

    pub(crate) fn write(&self, value: Value) {
        self.0.borrow_mut().set("value".into(), value);
    }
}

impl fmt::Debug for LocalCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A stored closure or collection can point back to this cell.
        write!(f, "LocalCell({:p})", Rc::as_ptr(&self.0))
    }
}

/// A callable with a traced capture environment. Only the JIT bridge
/// constructs these, after checking the runtime tag and apply entry.
#[derive(Debug, Clone)]
pub struct CompiledClosure(pub(crate) Root, pub(crate) Option<Rc<crate::jit::Guard>>);

impl CompiledClosure {
    fn key(&self) -> (u64, *const std::ffi::c_void, *const std::ffi::c_void) {
        unsafe { (*(*self.0.ptr()).payload.closure_val).key() }
    }
}

impl PartialEq for CompiledClosure {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for CompiledClosure {}
impl Hash for CompiledClosure {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state)
    }
}
impl PartialOrd for CompiledClosure {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for CompiledClosure {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl Value {
    pub fn list(values: Vec<Value>) -> Self {
        Self::List(values.into())
    }
    pub fn vector(values: Vec<Value>) -> Self {
        Self::Vector(values.into())
    }

    /// Visit syntax in source order or an already materialized map in its own order.
    pub(crate) fn map_entries(&self) -> impl Iterator<Item = (&Value, &Value)> {
        let (pairs, map) = match self {
            Self::MapLiteral(pairs) => (pairs.as_slice(), None),
            Self::Map(map) => (&[][..], Some(map)),
            _ => unreachable!("expected map or map literal"),
        };
        pairs
            .iter()
            .map(|(k, v)| (k, v))
            .chain(map.into_iter().flatten())
    }

    /// Map operations on macro arguments inspect a data view. Leave nested
    /// values intact so that a macro can still emit them as code.
    pub(crate) fn map_view(&self) -> std::borrow::Cow<'_, Self> {
        match self {
            Self::MapLiteral(_) => std::borrow::Cow::Owned(self.clone().into_map_view()),
            _ => std::borrow::Cow::Borrowed(self),
        }
    }

    pub(crate) fn into_map_view(self) -> Self {
        match self {
            Self::MapLiteral(pairs) => {
                Self::Map(pairs.into_iter().map(|(k, v)| (k.into_data(), v)).collect())
            }
            other => other,
        }
    }

    /// Lookup uses strict runtime keys, including maps nested in sequences.
    pub(crate) fn data_key(&self) -> std::borrow::Cow<'_, Self> {
        fn has_syntax(value: &Value) -> bool {
            match value {
                Value::MapLiteral(_) => true,
                Value::List(xs) | Value::Vector(xs) => xs.iter().any(has_syntax),
                Value::Map(m) => m.values().any(has_syntax),
                _ => false,
            }
        }
        if has_syntax(self) {
            std::borrow::Cow::Owned(self.clone().into_data())
        } else {
            std::borrow::Cow::Borrowed(self)
        }
    }

    /// Turn syntax into ordinary quoted data without evaluating any subtree.
    pub(crate) fn into_data(self) -> Self {
        match self {
            Self::List(xs) => Self::List(xs.into_iter().map(Self::into_data).collect()),
            Self::Vector(xs) => Self::Vector(xs.into_iter().map(Self::into_data).collect()),
            Self::MapLiteral(xs) => Self::Map(
                xs.into_iter()
                    .map(|(k, v)| (k.into_data(), v.into_data()))
                    .collect(),
            ),
            Self::Map(xs) => Self::Map(
                xs.into_iter()
                    .map(|(k, v)| (k.into_data(), v.into_data()))
                    .collect(),
            ),
            other => other,
        }
    }

    fn discriminant(&self) -> u8 {
        match self {
            Value::Nil => 0,
            Value::Bool(_) => 1,
            Value::Integer(_) => 2,
            Value::Float(_) => 3,
            Value::Symbol(_) => 4,
            Value::Keyword(_) => 5,
            Value::String(_) => 6,
            Value::Error(_) => 7,
            Value::List(_) => 8,
            Value::Vector(_) => 9,
            Value::Map(_) => 10,
            Value::NativeFunc(_) => 11,
            Value::UserFunc { .. } => 12,
            Value::Macro { .. } => 13,
            Value::Channel(_) => 14,
            Value::Atom(_) => 15,
            Value::MapLiteral(_) => 16,
            Value::Set(_) => 17,
            Value::Ref(_) => 18,
            Value::Task(_) => 19,
            Value::Compiled(_) => 20,
            Value::LocalCell(_) => 21,
        }
    }

    /// Canonical truthiness check for DLisp values.
    /// Nil, Bool(false), and Integer(0) are falsy; everything else is truthy.
    pub fn is_truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false) | Value::Integer(0))
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Nil, Value::Nil) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Integer(a), Value::Integer(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
            (Value::Symbol(a), Value::Symbol(b)) => a == b,
            (Value::Keyword(a), Value::Keyword(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Error(a), Value::Error(b)) => a == b,
            (Value::List(a), Value::List(b)) => a == b,
            (Value::Vector(a), Value::Vector(b)) => a == b,
            (Value::MapLiteral(a), Value::MapLiteral(b)) => a == b,
            (Value::Map(a), Value::Map(b)) => a == b,
            (Value::Set(a), Value::Set(b)) => a == b,
            #[allow(clippy::fn_to_numeric_cast)]
            (Value::NativeFunc(a), Value::NativeFunc(b)) => (*a as usize) == (*b as usize),
            (
                Value::UserFunc {
                    args: a_args,
                    rest_param: a_rest,
                    body: a_body,
                    jit_code: a_jit,
                    env: a_env,
                },
                Value::UserFunc {
                    args: b_args,
                    rest_param: b_rest,
                    body: b_body,
                    jit_code: b_jit,
                    env: b_env,
                },
            ) => {
                a_args == b_args
                    && a_rest == b_rest
                    && a_body == b_body
                    && a_jit == b_jit
                    && match (a_env, b_env) {
                        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    }
            }
            (
                Value::Macro {
                    args: a_args,
                    rest_param: a_rest,
                    body: a_body,
                },
                Value::Macro {
                    args: b_args,
                    rest_param: b_rest,
                    body: b_body,
                },
            ) => a_args == b_args && a_rest == b_rest && a_body == b_body,
            (Value::Compiled(a), Value::Compiled(b)) => a == b,
            (Value::LocalCell(a), Value::LocalCell(b)) => Rc::ptr_eq(&a.0, &b.0),
            (Value::Channel(a), Value::Channel(b)) => a == b,
            (Value::Task(a), Value::Task(b))
            | (Value::Ref(a), Value::Ref(b))
            | (Value::Atom(a), Value::Atom(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Value {}

impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.discriminant().hash(state);
        match self {
            Value::Nil => {}
            Value::Bool(b) => b.hash(state),
            Value::Integer(i) => i.hash(state),
            Value::Float(f) => f.to_bits().hash(state),
            Value::Symbol(s) => s.hash(state),
            Value::Keyword(s) => s.hash(state),
            Value::String(s) => s.hash(state),
            Value::Error(e) => e.hash(state),
            Value::List(l) => l.hash(state),
            Value::Vector(v) => v.hash(state),
            Value::MapLiteral(m) => m.hash(state),
            Value::Set(m) => {
                let mut xs: Vec<_> = m.iter().collect();
                xs.sort();
                xs.hash(state);
            }
            Value::Map(m) => {
                // HashMap is not Hash, need custom strategy.
                // Sort entries by key (Value implements Ord) and hash.
                let mut entries: Vec<_> = m.iter().collect();
                entries.sort_by_key(|(k1, _)| *k1);
                for (k, v) in entries {
                    k.hash(state);
                    v.hash(state);
                }
            }
            Value::Compiled(f) => f.hash(state),
            Value::NativeFunc(f) => (*f as usize).hash(state),
            Value::UserFunc {
                args,
                rest_param,
                body,
                jit_code,
                env,
            } => {
                args.hash(state);
                rest_param.hash(state);
                body.hash(state);
                jit_code.hash(state);
                if let Some(env) = env {
                    (Rc::as_ptr(env) as usize).hash(state);
                } else {
                    0usize.hash(state);
                }
            }
            Value::Macro {
                args,
                rest_param,
                body,
            } => {
                args.hash(state);
                rest_param.hash(state);
                body.hash(state);
            }
            Value::LocalCell(cell) => Rc::as_ptr(&cell.0).hash(state),
            Value::Channel(addr) | Value::Atom(addr) | Value::Ref(addr) | Value::Task(addr) => {
                addr.hash(state)
            }
        }
    }
}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.discriminant() != other.discriminant() {
            return self.discriminant().cmp(&other.discriminant());
        }
        match (self, other) {
            (Value::Nil, Value::Nil) => Ordering::Equal,
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Integer(a), Value::Integer(b)) => a.cmp(b),
            // Handle float NaN ordering
            (Value::Float(a), Value::Float(b)) => a.total_cmp(b),
            (Value::Symbol(a), Value::Symbol(b)) => a.cmp(b),
            (Value::Keyword(a), Value::Keyword(b)) => a.cmp(b),
            (Value::String(a), Value::String(b)) => a.cmp(b),
            (Value::Error(a), Value::Error(b)) => a.cmp(b),
            (Value::List(a), Value::List(b)) => a.cmp(b),
            (Value::Vector(a), Value::Vector(b)) => a.cmp(b),
            (Value::MapLiteral(a), Value::MapLiteral(b)) => a.cmp(b),
            (Value::Set(a), Value::Set(b)) => {
                let mut left: Vec<_> = a.iter().collect();
                let mut right: Vec<_> = b.iter().collect();
                left.sort();
                right.sort();
                left.cmp(&right)
            }
            (Value::Map(a), Value::Map(b)) => {
                // To compare maps, we can sort them and compare entries
                let mut entries_a: Vec<_> = a.iter().collect();
                let mut entries_b: Vec<_> = b.iter().collect();
                entries_a.sort_by_key(|(k1, _)| *k1);
                entries_b.sort_by_key(|(k1, _)| *k1);
                // Lexicographical comparison of sorted entries
                for ((k1, v1), (k2, v2)) in entries_a.iter().zip(entries_b.iter()) {
                    match k1.cmp(k2) {
                        Ordering::Equal => match v1.cmp(v2) {
                            Ordering::Equal => continue,
                            ord => return ord,
                        },
                        ord => return ord,
                    }
                }
                entries_a.len().cmp(&entries_b.len())
            }
            (Value::NativeFunc(a), Value::NativeFunc(b)) => (*a as usize).cmp(&(*b as usize)),
            (
                Value::UserFunc {
                    args: a_a,
                    rest_param: a_r,
                    body: a_b,
                    jit_code: a_jit,
                    env: a_env,
                },
                Value::UserFunc {
                    args: b_a,
                    rest_param: b_r,
                    body: b_b,
                    jit_code: b_jit,
                    env: b_env,
                },
            ) => a_a
                .cmp(b_a)
                .then_with(|| a_r.cmp(b_r))
                .then_with(|| a_b.cmp(b_b))
                .then_with(|| a_jit.cmp(b_jit))
                .then_with(|| {
                    a_env
                        .as_ref()
                        .map(Rc::as_ptr)
                        .cmp(&b_env.as_ref().map(Rc::as_ptr))
                }),
            (
                Value::Macro {
                    args: a_a,
                    rest_param: a_r,
                    body: a_b,
                },
                Value::Macro {
                    args: b_a,
                    rest_param: b_r,
                    body: b_b,
                },
            ) => a_a
                .cmp(b_a)
                .then_with(|| a_r.cmp(b_r))
                .then_with(|| a_b.cmp(b_b)),
            (Value::Compiled(a), Value::Compiled(b)) => a.cmp(b),
            (Value::LocalCell(a), Value::LocalCell(b)) => Rc::as_ptr(&a.0).cmp(&Rc::as_ptr(&b.0)),
            (Value::Channel(a), Value::Channel(b)) => a.cmp(b),
            (Value::Task(a), Value::Task(b))
            | (Value::Ref(a), Value::Ref(b))
            | (Value::Atom(a), Value::Atom(b)) => a.cmp(b),
            _ => Ordering::Equal, // Should be covered by discriminant check
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Integer(n) => write!(f, "{}", n),
            Value::Float(n) => write!(f, "{}", n),
            Value::Bool(b) => write!(f, "{}", b),
            Value::Symbol(s) => write!(f, "{}", s),
            Value::Keyword(s) => write!(f, ":{}", s),
            Value::String(s) => write!(f, "{}", s),
            Value::Error(e) => write!(f, "<error {}>", e),
            Value::List(l) => {
                write!(f, "(")?;
                for (i, v) in l.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{}", v)?;
                }
                write!(f, ")")
            }
            Value::Vector(l) => {
                write!(f, "[")?;
                for (i, v) in l.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{}", v)?;
                }
                write!(f, "]")
            }
            Value::Map(_) | Value::MapLiteral(_) => {
                write!(f, "{{")?;
                for (i, (k, v)) in self.map_entries().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{} {}", k, v)?;
                }
                write!(f, "}}")
            }
            Value::Set(xs) => {
                write!(f, "#{{")?;
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    write!(f, "{x}")?;
                }
                write!(f, "}}")
            }
            Value::Nil => write!(f, "nil"),
            Value::NativeFunc(_) => write!(f, "<native-func>"),
            Value::UserFunc { .. } | Value::Compiled(_) | Value::LocalCell(_) => {
                write!(f, "<user-func>")
            }
            Value::Macro { .. } => write!(f, "<macro>"),
            Value::Channel(_) => write!(f, "<channel>"),
            Value::Task(_) => write!(f, "<task>"),
            Value::Ref(_) => write!(f, "<ref>"),
            Value::Atom(_) => write!(f, "<atom>"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closure_key_order_distinguishes_scope_and_code() {
        let function = |env, jit_code| Value::UserFunc {
            args: vec![],
            rest_param: None,
            body: vec![Value::Nil],
            env: Some(env),
            jit_code,
        };
        let first = crate::interpreter::default_env();
        let a = function(first.clone(), None);
        let b = function(crate::interpreter::default_env(), None);
        let c = function(first, Some(1));
        assert_ne!(a.cmp(&b), Ordering::Equal);
        assert_ne!(a.cmp(&c), Ordering::Equal);
    }
}
