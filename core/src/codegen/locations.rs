//! AOT call sites. Only failure edges emit a call into the runtime.
use crate::ast::Value;
use crate::parser::{SourceId, SyntaxSpan};
use cranelift_module::{DataDescription, DataId, Module};
use std::collections::HashMap;

#[derive(Copy, Clone)]
pub struct Location {
    pub file: DataId,
    pub line: usize,
    pub column: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Default)]
pub struct Locations {
    files: HashMap<String, DataId>,
    // The compiler keeps the expanded trees alive until all lowering is done.
    // Nonempty list buffers are unique even for identical forms. This key
    // never gets dereferenced or emitted into the object.
    calls: HashMap<usize, Location>,
}

impl Locations {
    pub fn get(&self, list: &[Value]) -> Option<Location> {
        self.calls.get(&(list.as_ptr() as usize)).copied()
    }

    pub(crate) fn record(
        &mut self,
        module: &mut impl Module,
        value: &Value,
        source: &SourceId,
        syntax: &SyntaxSpan,
    ) -> Result<(), String> {
        if !self.files.contains_key(source.name()) {
            let data = module
                .declare_anonymous_data(false, false)
                .map_err(|e| e.to_string())?;
            let mut desc = DataDescription::new();
            let bytes = std::ffi::CString::new(source.name()).map_err(|e| e.to_string())?;
            desc.define(bytes.into_bytes_with_nul().into_boxed_slice());
            module.define_data(data, &desc).map_err(|e| e.to_string())?;
            self.files.insert(source.name().into(), data);
        }
        let file = self.files[source.name()];
        let text = source.text();
        let mut work = vec![(value, syntax, false)];
        while let Some((value, syntax, generated)) = work.pop() {
            let start = syntax.span.start;
            let end = syntax.span.end;
            let original = &text[start..end];
            let children = &syntax.children;
            let mut visit = |child, index, matched| {
                if !generated && matched {
                    work.push((child, &children[index], false));
                } else {
                    // Generated containers and defun headers may not have
                    // their own failure edges. Pass the macro site through.
                    work.push((child, syntax, true));
                }
            };
            match value {
                Value::List(list) if !list.is_empty() => {
                    let (line, column) = source.line_column(start);
                    self.calls.insert(
                        list.as_ptr() as usize,
                        Location {
                            file,
                            line,
                            column,
                            start,
                            end,
                        },
                    );
                    if matches!(&list[0], Value::Symbol(op) if op=="quote") {
                        continue;
                    }
                    let matched = original.starts_with('(')
                        && list.len() == children.len()
                        && match &list[0] {
                            Value::Symbol(op) => {
                                let head = children[0].span;
                                op.starts_with(crate::forms::modules::INTERNAL_PREFIX)
                                    || *op == text[head.start..head.end]
                            }
                            _ => true,
                        };
                    for (i, child) in list.iter().enumerate() {
                        visit(child, i, matched)
                    }
                }
                Value::Vector(v) => {
                    let matched = original.starts_with('[') && v.len() == children.len();
                    for (i, child) in v.iter().enumerate() {
                        visit(child, i, matched)
                    }
                }
                Value::MapLiteral(m) => {
                    let matched = original.starts_with('{') && m.len() * 2 == children.len();
                    for (i, (k, v)) in m.iter().enumerate() {
                        visit(k, i * 2, matched);
                        visit(v, i * 2 + 1, matched);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
