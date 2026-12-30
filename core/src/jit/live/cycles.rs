//! Trial deletion for lexical environments. Count internal Rc references,
//! then propagate reachability from every unmatched reference. A pending
//! value adds a conditional edge from a GC slot, not an unconditional root.
use super::{Registry, Scope};
use crate::{ast::Value, environment::Environment};
use dlisp_runtime::gc::{Root, trace_cycles};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

#[derive(Default)]
pub(crate) struct Candidates {
    scopes: HashMap<usize, Weak<RefCell<Environment>>>,
    registries: HashMap<usize, Weak<RefCell<Registry>>>,
    writes: usize,
}

impl Candidates {
    pub(crate) fn scope(&mut self, scope: &Scope) {
        if scope.borrow().parent.is_some() {
            self.cell(scope);
        }
    }

    pub(crate) fn cell(&mut self, scope: &Scope) {
        self.scopes
            .insert(Rc::as_ptr(scope) as usize, Rc::downgrade(scope));
        self.writes += 1;
    }

    pub(crate) fn assignment(&mut self, env: &Scope, name: &str, value: &Value) {
        let mut scope = env.clone();
        loop {
            let current = scope.borrow();
            if current.values.contains_key(name) {
                if let Some(slot) = current.live.shared(name) {
                    self.shared(&slot);
                } else if matches!(
                    value,
                    Value::UserFunc { .. }
                        | Value::LocalCell(_)
                        | Value::Macro { .. }
                        | Value::Vector(_)
                        | Value::List(_)
                        | Value::Map(_)
                        | Value::MapLiteral(_)
                        | Value::Set(_)
                        | Value::Error(_)
                ) {
                    self.scope(&scope);
                }
                return;
            }
            let Some(parent) = current.parent.clone() else {
                return;
            };
            drop(current);
            scope = parent;
        }
    }

    pub(crate) fn shared(&mut self, slot: &super::SharedSlot) {
        let owner = &slot.owner.0;
        if !owner.borrow().pending.is_empty() {
            self.registries
                .insert(Rc::as_ptr(owner) as usize, Rc::downgrade(owner));
            self.writes += 1;
        }
    }

    pub(crate) fn checkpoint(&mut self, outer: bool) {
        if (!outer && self.writes < 128) || (self.scopes.is_empty() && self.registries.is_empty()) {
            return;
        }
        self.writes = 0;
        self.collect();
        self.scopes.retain(|_, s| s.strong_count() != 0);
        self.registries.retain(|_, r| {
            r.upgrade()
                .is_some_and(|r| !r.try_borrow().is_ok_and(|r| r.pending.is_empty()))
        });
    }

    #[inline(never)]
    fn collect(&self) -> Option<()> {
        let registries: Vec<_> = self.registries.values().filter_map(Weak::upgrade).collect();
        let mut registries = registries
            .iter()
            .map(|r| r.try_borrow_mut().ok())
            .collect::<Option<Vec<_>>>()?;
        let mut graph = Graph {
            trace_gc: !registries.is_empty(),
            ..Default::default()
        };
        for scope in self.scopes.values().filter_map(Weak::upgrade) {
            graph.insert(&scope);
        }
        let mut pending = Vec::new();
        for registry in &mut registries {
            registry.pending.retain(|_, p| p.alive());
            for entry in registry.pending.values_mut() {
                let mut edges = Edges::default();
                graph.value(&mut entry.value, &mut edges);
                pending.push((&*entry, edges));
            }
        }
        graph.scan()?;
        let mut live = HashSet::new();
        for (i, scope) in graph.scopes.iter().enumerate() {
            // The graph itself holds one reference per scope.
            if Rc::strong_count(scope) != graph.nodes[i].incoming + 1 {
                graph.mark(&[i], &mut live);
            }
        }

        if !pending.is_empty() {
            // Make one ownership decision per pin. A task dropping a clone
            // between two paths must not make us link just the second one.
            let mut counts = HashMap::new();
            for edges in pending.iter().map(|(_, e)| e).chain(
                graph
                    .nodes
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !live.contains(i))
                    .map(|(_, n)| &n.edges),
            ) {
                for root in &edges.roots {
                    counts.entry(root.pin_id()).or_insert((root, 0)).1 += 1;
                }
            }
            // One pin clone per recorded edge plus the actual value.
            // Any external clone, e.g. an argument or task, keeps it strong.
            counts.retain(|_, (root, count)| root.pin_owners() == 2 * *count);
            let mut owners = Vec::new();
            let mut pins = HashMap::new();
            for (entry, edges) in &pending {
                let mut reachable = HashSet::new();
                graph.mark(&edges.scopes, &mut reachable);
                let mut links = Vec::new();
                for root in edges.roots.iter().chain(
                    reachable
                        .iter()
                        .filter(|i| !live.contains(i))
                        .flat_map(|i| &graph.nodes[*i].edges.roots),
                ) {
                    if counts.contains_key(&root.pin_id()) {
                        pins.insert(root.pin_id(), root);
                        links.push(root);
                    }
                }
                owners.push((&entry.marker, links));
            }
            // SAFETY: only pins exclusively owned by the trial graph are
            // suspended. Roots here are runtime handles or shared word bases.
            // No callbacks or awaits until all dead edges have been removed.
            unsafe { trace_cycles(&owners, &pins.into_values().collect::<Vec<_>>()) };
            for (entry, edges) in &pending {
                if entry.alive() {
                    graph.mark(&edges.scopes, &mut live);
                }
            }
            drop(pending);
            for registry in &mut registries {
                registry.pending.retain(|_, p| p.alive());
            }
        }
        for (i, scope) in graph.scopes.iter().enumerate() {
            if !live.contains(&i) {
                scope.borrow_mut().values.clear();
            }
        }
        Some(())
    }
}

#[derive(Default)]
struct Graph {
    trace_gc: bool,
    ids: HashMap<usize, usize>,
    scopes: Vec<Scope>,
    nodes: Vec<Node>,
}

#[derive(Default)]
struct Node {
    incoming: usize,
    edges: Edges,
}

#[derive(Default)]
struct Edges {
    scopes: Vec<usize>,
    roots: Vec<Root>,
}

impl Graph {
    fn insert(&mut self, scope: &Scope) -> usize {
        *self
            .ids
            .entry(Rc::as_ptr(scope) as usize)
            .or_insert_with(|| {
                self.scopes.push(scope.clone());
                self.nodes.push(Node::default());
                self.nodes.len() - 1
            })
    }

    fn edge(&mut self, scope: &Scope, edges: &mut Edges) {
        // A session root owns global variables and the pending table.
        // A self-edge can already be mutably borrowed during this scan.
        if scope.try_borrow().is_ok_and(|s| s.parent.is_none()) {
            return;
        }
        self.cell_edge(scope, edges);
    }

    fn cell_edge(&mut self, scope: &Scope, edges: &mut Edges) {
        let id = self.insert(scope);
        self.nodes[id].incoming += 1;
        edges.scopes.push(id);
    }

    fn scan(&mut self) -> Option<()> {
        let mut i = 0;
        while i < self.scopes.len() {
            let scope = self.scopes[i].clone();
            let mut env = scope.try_borrow_mut().ok()?;
            let mut edges = Edges::default();
            if let Some(parent) = &env.parent {
                self.edge(parent, &mut edges);
            }
            for v in env.values.values_mut() {
                self.value(v, &mut edges);
            }
            // Environment clones can share a registry. Never subtract one
            // of its pins twice, or when a clone can still read that slot.
            if self.trace_gc && Rc::strong_count(&env.live.0) == 1 {
                let bindings = env.live.0.try_borrow().ok()?;
                edges
                    .roots
                    .extend(bindings.shared.values().map(|s| s.root.clone()));
            }
            self.nodes[i].edges = edges;
            i += 1;
        }
        Some(())
    }

    fn mark(&self, starts: &[usize], live: &mut HashSet<usize>) {
        let mut todo = starts.to_vec();
        while let Some(i) = todo.pop() {
            if live.insert(i) {
                todo.extend_from_slice(&self.nodes[i].edges.scopes);
            }
        }
    }

    fn value(&mut self, value: &mut Value, edges: &mut Edges) {
        self.owned(value, edges, 0)
    }

    fn owned(&mut self, value: &mut Value, edges: &mut Edges, depth: usize) {
        if depth > 32 {
            return;
        }
        match value {
            // A function owns its capture directly. Even a large body
            // cannot hide this reference. eval can embed further functions.
            Value::UserFunc { body, .. } | Value::Macro { body, .. } => {
                for expr in body {
                    self.owned(expr, edges, depth + 1);
                }
                if let Value::UserFunc {
                    env: Some(scope), ..
                } = value
                {
                    self.edge(scope, edges);
                }
            }
            Value::LocalCell(cell) => self.cell_edge(&cell.0, edges),
            Value::Compiled(f) if self.trace_gc => edges.roots.push(f.0.clone()),
            Value::Atom(r) | Value::Ref(r) | Value::Task(r) | Value::Channel(r)
                if self.trace_gc =>
            {
                edges.roots.push(r.clone())
            }
            Value::Error(v) => self.owned(v, edges, depth + 1),
            Value::MapLiteral(entries) => {
                for (k, v) in entries {
                    self.owned(k, edges, depth + 1);
                    self.owned(v, edges, depth + 1);
                }
            }
            Value::List(_) | Value::Vector(_) | Value::Map(_) | Value::Set(_) => {
                // Persistent storage may also be held outside this graph.
                // Only subtract references owned by an independent copy.
                let mut inner = Edges::default();
                if let Some(copy) = self.detach(value, &mut inner, depth, &mut 4096) {
                    if inner.scopes.is_empty() && inner.roots.is_empty() {
                        return;
                    }
                    *value = copy;
                    edges.scopes.extend(inner.scopes);
                    edges.roots.extend(inner.roots);
                } else {
                    // Oversized data stays opaque and thus externally rooted.
                    for i in inner.scopes {
                        self.nodes[i].incoming -= 1;
                    }
                }
            }
            _ => {}
        }
    }

    fn detach(
        &mut self,
        value: &Value,
        edges: &mut Edges,
        depth: usize,
        left: &mut usize,
    ) -> Option<Value> {
        if depth > 32 || *left == 0 {
            return None;
        }
        // Charge large strings against the copy budget too. A single
        // shared buffer can otherwise be duplicated in every saved scope.
        let bytes = match value {
            Value::String(s) | Value::Symbol(s) | Value::Keyword(s) => s.len(),
            Value::UserFunc {
                args, rest_param, ..
            }
            | Value::Macro {
                args, rest_param, ..
            } => args.iter().chain(rest_param).map(String::len).sum(),
            _ => 0,
        };
        *left = left.checked_sub(1 + bytes / 32)?;
        let mut copy = |v: &Value| self.detach(v, edges, depth + 1, left);
        Some(match value {
            Value::LocalCell(cell) => {
                self.cell_edge(&cell.0, edges);
                value.clone()
            }
            // eval may have embedded real closures in the body, even
            // under quoted syntax. Charge them to the same traversal.
            Value::UserFunc {
                args,
                rest_param,
                body,
                jit_code,
                env,
            } => {
                let body = body.iter().map(copy).collect::<Option<_>>()?;
                if let Some(scope) = env {
                    self.edge(scope, edges);
                }
                Value::UserFunc {
                    args: args.clone(),
                    rest_param: rest_param.clone(),
                    body,
                    jit_code: *jit_code,
                    env: env.clone(),
                }
            }
            Value::Macro {
                args,
                rest_param,
                body,
            } => Value::Macro {
                args: args.clone(),
                rest_param: rest_param.clone(),
                body: body.iter().map(copy).collect::<Option<_>>()?,
            },
            Value::List(xs) => Value::List(xs.iter().map(copy).collect::<Option<_>>()?),
            Value::Vector(xs) => Value::Vector(xs.iter().map(copy).collect::<Option<_>>()?),
            Value::Map(map) => {
                let mut out = map.new_from();
                for (k, v) in map {
                    out.insert(copy(k)?, copy(v)?);
                }
                Value::Map(out)
            }
            Value::Set(set) => {
                let mut out = set.new_from();
                for v in set {
                    out.insert(copy(v)?);
                }
                Value::Set(out)
            }
            Value::MapLiteral(xs) => Value::MapLiteral(
                xs.iter()
                    .map(|(k, v)| Some((copy(k)?, copy(v)?)))
                    .collect::<Option<_>>()?,
            ),
            Value::Error(v) => Value::Error(Box::new(copy(v)?)),
            _ => {
                let mut v = value.clone();
                self.value(&mut v, edges);
                v
            }
        })
    }
}
