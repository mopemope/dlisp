//! An empty file supplies no header. A rename of a computed column
//! selected by index can nevertheless force a particular input width.
//! Check those widths without allocating a row of potentially huge size.
use super::{NativeLoop, Options, Value};
use std::collections::HashSet;

#[derive(Default)]
struct Slots {
    count: usize,
    // An input cast by name cannot also be cast by index.
    uncast: usize,
}

impl Slots {
    // After placing required names, how many more casts by name can
    // this group accommodate? Place names without casts on indexed
    // casts first so they leave as many uncast slots as possible.
    fn spare_uncast(&self, available: usize, cast_by_index: usize) -> Option<usize> {
        let spare = available.checked_sub(self.count)?;
        let uncast = (available - cast_by_index).checked_sub(self.uncast)?;
        Some(spare.min(uncast))
    }
}

impl Options {
    pub fn validate_empty_header(&self) -> Result<(), String> {
        let (Some(columns), Some(rename)) = (&self.columns, &self.rename) else {
            return Ok(());
        };
        let mut ticks = NativeLoop::default();
        let named: HashSet<_> = columns.iter().filter_map(Value::as_str).collect();
        let computed: Vec<_> = self
            .computed
            .iter()
            .filter_map(|(name, _)| name.as_deref())
            .collect();
        let required = |n: &&str| rename.contains_key(*n) && !named.contains(*n);
        let Some(first) = computed.iter().position(required) else {
            return Ok(());
        };
        let needed = computed.iter().copied().filter(required).count();
        let targets: HashSet<_> = rename.values().map(String::as_str).collect();

        // A named input either needs an indexed selection (rename), must
        // avoid it (already selected or would collide), or can use either.
        let mut originals: HashSet<_> = named
            .iter()
            .copied()
            .chain(rename.keys().map(String::as_str))
            .collect();
        for name in &computed {
            originals.remove(name);
        }
        let mut minimum = self.casts.len().max(1);
        for column in self.input_columns() {
            ticks.step()?;
            if let Some(name) = column.as_str() {
                originals.insert(name);
            } else if let Some(index) = column.as_u64() {
                minimum = minimum.max((index as usize).saturating_add(1));
            }
        }
        minimum = minimum.max(originals.len());
        let cast_names: HashSet<_> = self.casts.iter().filter_map(|(c, _)| c.as_str()).collect();
        let cast_indices: HashSet<_> = self.casts.iter().filter_map(|(c, _)| c.as_u64()).collect();
        let mut selected = Slots::default();
        let mut other = Slots::default();
        for name in originals {
            ticks.step()?;
            let slots = if required(&name) {
                &mut selected
            } else if named.contains(name) || targets.contains(name) {
                &mut other
            } else {
                continue;
            };
            slots.count += 1;
            slots.uncast += usize::from(cast_names.contains(name));
        }

        let mut indices: Vec<_> = columns.iter().filter_map(Value::as_u64).collect();
        indices.sort_unstable();
        let flexible_casts = cast_names.len() - selected.uncast - other.uncast;
        let indexed_casts = indices.iter().filter(|i| cast_indices.contains(i)).count();
        // All cast indices are below the minimum width. The index of the
        // first required computed column fixes the start of the suffix.
        'candidate: for &index in indices.iter().rev() {
            ticks.step()?;
            let Some(width) = (index as usize).checked_sub(first) else {
                break;
            };
            if width < minimum || *indices.last().unwrap() as usize - width >= computed.len() {
                break;
            }
            let inputs = indices.partition_point(|&i| (i as usize) < width);
            let Some(left) = selected.spare_uncast(inputs, indexed_casts) else {
                continue;
            };
            let Some(right) =
                other.spare_uncast(width - inputs, cast_indices.len() - indexed_casts)
            else {
                continue;
            };
            if left + right < flexible_casts {
                continue;
            }
            let mut found = 0;
            for &i in &indices[inputs..] {
                ticks.step()?;
                let name = computed[i as usize - width];
                if named.contains(name) {
                    continue 'candidate;
                }
                if rename.contains_key(name) {
                    found += 1;
                } else if targets.contains(name) {
                    continue 'candidate;
                }
            }
            if found == needed {
                return Ok(());
            }
        }
        Err("convert-records :rename cannot select the computed columns at these indices".into())
    }
}
