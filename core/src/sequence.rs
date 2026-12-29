//! Persistent data sequences. Syntax consumers can still borrow a contiguous
//! slice. The slice cache is shared by clones and discarded on the next edit.
use crate::ast::Value;
use std::{cell::OnceCell, ops::Deref, rc::Rc};

#[derive(Clone, Default)]
pub struct Sequence(Rc<Storage>);

#[derive(Default)]
struct Storage {
    tree: imbl::Vector<Value>,
    flat: OnceCell<Vec<Value>>,
    // A traced snapshot is shared only by clones of this exact version.
    vector: OnceCell<Box<crate::jit_runner::VectorSnapshot>>,
}

impl Sequence {
    fn edit(&mut self) -> &mut imbl::Vector<Value> {
        // Never copy the slice cache when forking a version.
        if Rc::get_mut(&mut self.0).is_none() {
            self.0 = Rc::new(Storage {
                tree: self.0.tree.clone(),
                flat: OnceCell::new(),
                vector: OnceCell::new(),
            });
        }
        let storage = Rc::get_mut(&mut self.0).unwrap();
        storage.flat.take();
        storage.vector.take();
        &mut storage.tree
    }
    pub(crate) fn vector_snapshot(&self) -> &OnceCell<Box<crate::jit_runner::VectorSnapshot>> {
        &self.0.vector
    }

    pub fn push(&mut self, value: Value) {
        self.edit().push_back(value);
    }
    pub fn push_front(&mut self, value: Value) {
        self.edit().push_front(value);
    }
    pub fn pop_front(&mut self) -> Option<Value> {
        self.edit().pop_front()
    }
    pub fn len(&self) -> usize {
        self.0.tree.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.tree.is_empty()
    }
    pub fn get(&self, index: usize) -> Option<&Value> {
        self.0.tree.get(index)
    }
    pub fn first(&self) -> Option<&Value> {
        self.get(0)
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Value> + ExactSizeIterator {
        self.0.tree.iter()
    }
}

impl Deref for Sequence {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        self.0.flat.get_or_init(|| self.iter().cloned().collect())
    }
}
impl FromIterator<Value> for Sequence {
    fn from_iter<I: IntoIterator<Item = Value>>(items: I) -> Self {
        Self(Rc::new(Storage {
            tree: items.into_iter().collect(),
            flat: OnceCell::new(),
            vector: OnceCell::new(),
        }))
    }
}
impl From<Vec<Value>> for Sequence {
    fn from(items: Vec<Value>) -> Self {
        items.into_iter().collect()
    }
}
impl IntoIterator for Sequence {
    type Item = Value;
    type IntoIter = <imbl::Vector<Value> as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        match Rc::try_unwrap(self.0) {
            Ok(storage) => storage.tree,
            Err(storage) => storage.tree.clone(),
        }
        .into_iter()
    }
}
impl<'a> IntoIterator for &'a Sequence {
    type Item = &'a Value;
    type IntoIter = <&'a imbl::Vector<Value> as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        (&self.0.tree).into_iter()
    }
}
impl std::fmt::Debug for Sequence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self).finish()
    }
}
impl PartialEq for Sequence {
    fn eq(&self, other: &Self) -> bool {
        self.0.tree == other.0.tree
    }
}
impl Eq for Sequence {}
impl PartialOrd for Sequence {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Sequence {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.iter().cmp(other.iter())
    }
}
impl std::hash::Hash for Sequence {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.tree.hash(state)
    }
}
impl Sequence {
    pub fn as_slice(&self) -> &[Value] {
        self
    }
    pub fn get_mut(&mut self, i: usize) -> Option<&mut Value> {
        self.edit().get_mut(i)
    }
    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Value> + ExactSizeIterator {
        self.edit().iter_mut()
    }
    pub fn remove(&mut self, index: usize) -> Value {
        self.edit().remove(index)
    }
    pub fn swap(&mut self, i: usize, j: usize) {
        self.edit().swap(i, j)
    }
}
impl<'a> IntoIterator for &'a mut Sequence {
    type Item = &'a mut Value;
    type IntoIter = <&'a mut imbl::Vector<Value> as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.edit().into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persistent_edits_share_interior_elements_without_flattening() {
        let original: Sequence = (0..2048).map(Value::Integer).collect();
        let mut next = original.clone();
        next.push_front(Value::Nil);
        next.push(Value::Nil);
        assert!(std::ptr::eq(
            original.get(1024).unwrap(),
            next.get(1025).unwrap()
        ));
        assert!(original.0.flat.get().is_none() && next.0.flat.get().is_none());
        assert_eq!(original.first(), Some(&Value::Integer(0)));
        assert_eq!(next.first(), Some(&Value::Nil));
    }
}
