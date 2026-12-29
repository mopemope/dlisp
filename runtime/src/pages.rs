//! A sparse radix tree with GC-scanned nodes, immutable once published. Copying the root
//! shares all pages. An update allocates one page per level on its path.
use crate::gc::dlisp_gc_malloc;
use std::ptr::null_mut;

const BITS: usize = 4;
const WIDTH: usize = 1 << BITS;
type Link = *mut ();
type Branch = [Link; WIDTH];

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct Pages<T> {
    root: Link,
    shift: usize,
    marker: std::marker::PhantomData<T>,
}

impl<T: Copy + Default> Pages<T> {
    pub(crate) fn new() -> Self {
        Self {
            root: null_mut(),
            shift: 0,
            marker: std::marker::PhantomData,
        }
    }

    // The containing value must be reachable from a GC root. Only the leaf
    // level holds T; every inner level contains pointers to the next level.
    pub(crate) unsafe fn get(&self, index: usize) -> T {
        if (index >> self.shift) >= WIDTH {
            return T::default();
        }
        unsafe {
            let mut node = self.root;
            let mut shift = self.shift;
            while !node.is_null() {
                let slot = (index >> shift) & (WIDTH - 1);
                if shift == 0 {
                    return *node.cast::<T>().add(slot);
                }
                node = *node.cast::<Link>().add(slot);
                shift -= BITS;
            }
            T::default()
        }
    }

    fn grow(&mut self, index: usize) {
        while (index >> self.shift) >= WIDTH {
            let mut branch = [null_mut(); WIDTH];
            branch[0] = self.root;
            self.root = allocate(branch);
            self.shift += BITS;
        }
    }

    pub(crate) unsafe fn set(&mut self, index: usize, value: T) {
        self.grow(index);
        self.root = unsafe { replace(self.root, self.shift, index, value) };
    }
}

/// Construct an entirely new tree without copying the path on each write.
/// The builder cannot be cloned or initialized from a shared root. Its pages
/// become shareable only when finish consumes it.
pub(crate) struct PageBuilder<T>(Pages<T>);

impl<T: Copy + Default> PageBuilder<T> {
    pub(crate) fn new() -> Self {
        Self(Pages::new())
    }

    pub(crate) fn finish(self) -> Pages<T> {
        self.0
    }

    pub(crate) unsafe fn get(&self, index: usize) -> T {
        unsafe { self.0.get(index) }
    }

    // As with Pages, keep the builder reachable by the collector throughout.
    pub(crate) unsafe fn set(&mut self, index: usize, value: T) {
        self.0.grow(index);
        let mut link = &mut self.0.root;
        let mut shift = self.0.shift;
        unsafe {
            while shift != 0 {
                if link.is_null() {
                    *link = allocate([null_mut::<()>(); WIDTH]);
                }
                let slot = (index >> shift) & (WIDTH - 1);
                link = &mut *link.cast::<Link>().add(slot);
                shift -= BITS;
            }
            if link.is_null() {
                *link = allocate([T::default(); WIDTH]);
            }
            link.cast::<T>().add(index & (WIDTH - 1)).write(value);
        }
    }
}

fn allocate<T: Copy>(page: [T; WIDTH]) -> Link {
    let ptr = dlisp_gc_malloc(std::mem::size_of_val(&page)).cast::<[T; WIDTH]>();
    unsafe {
        ptr.write(page);
    }
    ptr.cast()
}

unsafe fn replace<T: Copy + Default>(node: Link, shift: usize, index: usize, value: T) -> Link {
    unsafe {
        let slot = (index >> shift) & (WIDTH - 1);
        if shift == 0 {
            let mut page = node
                .cast::<[T; WIDTH]>()
                .as_ref()
                .copied()
                .unwrap_or_default();
            page[slot] = value;
            allocate(page)
        } else {
            let mut branch = node.cast::<Branch>().as_ref().copied().unwrap_or_default();
            branch[slot] = replace(branch[slot], shift - BITS, index, value);
            allocate(branch)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn builder_grows_sparse_pages_and_publishes_a_persistent_tree() {
        crate::task::with_gc_registered(|| unsafe {
            let mut builder = PageBuilder::new();
            let indices = [0, 15, 16, 255, 4096, 42, 4097];
            for i in indices {
                builder.set(i, i + 1);
            }
            assert_eq!(builder.get(17), 0);
            let original = builder.finish();
            let mut fork = original;
            fork.set(4096, 99);
            for i in indices {
                assert_eq!(original.get(i), i + 1);
                assert_eq!(fork.get(i), if i == 4096 { 99 } else { i + 1 });
            }
        });
    }

    #[test]
    fn fork_copies_only_the_edited_path() {
        let mut original = Pages::new();
        crate::task::with_gc_registered(|| unsafe {
            for i in [0, 16, 255, 256, 400, 511] {
                original.set(i, i + 1);
            }
            let mut updated = original;
            updated.set(400, 0);
            assert_ne!(original.root, updated.root);
            assert_eq!(*original.root.cast::<Link>(), *updated.root.cast::<Link>());
            assert_ne!(
                *original.root.cast::<Link>().add(1),
                *updated.root.cast::<Link>().add(1)
            );
            for i in [0, 16, 255, 256, 400, 511] {
                assert_eq!(original.get(i), i + 1);
                assert_eq!(updated.get(i), if i == 400 { 0 } else { i + 1 });
            }
        });
    }
}
