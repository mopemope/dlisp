use crate::http_cancel::NativeLoop;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone)]
pub enum Argument<'a> {
    Keyword(&'a str),
    Text(&'a str),
    Data(Value),
    Function,
    Other,
}

#[derive(Default)]
pub(super) struct Options {
    pub header: bool,
    pub filter: Option<usize>,
    columns: Option<Vec<Value>>,
    rename: Option<BTreeMap<String, String>>,
}

impl Options {
    pub fn parse(args: &[Argument<'_>]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut iter = args.iter().enumerate().skip(4);
        let mut ticks = NativeLoop::default();
        while let Some((_, key)) = iter.next() {
            match key {
                Argument::Keyword("header") if !options.header => options.header = true,
                Argument::Keyword("columns") if options.columns.is_none() => {
                    let columns = match iter.next() {
                        Some((_, Argument::Data(Value::Array(columns)))) if !columns.is_empty() => {
                            columns
                        }
                        _ => {
                            return Err(
                                "convert-records :columns requires a non-empty vector".into()
                            );
                        }
                    };
                    let mut seen = HashSet::new();
                    for column in columns {
                        ticks.step()?;
                        if column.as_str().is_none_or(str::is_empty)
                            && column
                                .as_u64()
                                .and_then(|i| usize::try_from(i).ok())
                                .is_none()
                        {
                            return Err("convert-records :columns expects non-empty names or non-negative integer indices".into());
                        }
                        if !seen.insert(column) {
                            return Err(format!("convert-records duplicate column {column}"));
                        }
                    }
                    options.columns = Some(columns.clone());
                }
                Argument::Keyword("rename") if options.rename.is_none() => {
                    let Some((_, Argument::Data(Value::Object(names)))) = iter.next() else {
                        return Err("convert-records :rename requires a map".into());
                    };
                    let mut rename = BTreeMap::new();
                    for (key, value) in names {
                        ticks.step()?;
                        let Some(name) =
                            value.as_str().filter(|s| !s.is_empty() && !key.is_empty())
                        else {
                            return Err(
                                "convert-records :rename expects non-empty string names".into()
                            );
                        };
                        rename.insert(key.clone(), name.to_owned());
                    }
                    options.rename = Some(rename);
                }
                Argument::Keyword("filter") if options.filter.is_none() => {
                    let Some((index, Argument::Function)) = iter.next() else {
                        return Err("convert-records :filter requires a function".into());
                    };
                    options.filter = Some(index);
                }
                Argument::Keyword(key @ ("header" | "columns" | "rename" | "filter")) => {
                    return Err(format!("convert-records duplicate option :{key}"));
                }
                _ => {
                    return Err(
                        "convert-records expects :header, :columns, :rename or :filter".into(),
                    );
                }
            }
        }
        if !options.header
            && (options.rename.is_some() || options.columns.iter().flatten().any(Value::is_string))
        {
            return Err("convert-records named columns and :rename require :header".into());
        }
        // An empty input has no schema to resolve. Reject conflicts that
        // can be determined from the options alone before opening any file.
        if let Some(rename) = &options.rename {
            let mut targets = HashSet::new();
            for name in rename.values() {
                ticks.step()?;
                if !targets.insert(name.as_str()) {
                    return Err(format!("convert-records duplicate output name {name:?}"));
                }
            }
            if let Some(columns) = &options.columns {
                let mut selected = HashSet::new();
                for name in columns.iter().filter_map(Value::as_str) {
                    ticks.step()?;
                    if !rename.contains_key(name) && targets.contains(name) {
                        return Err(format!("convert-records duplicate output name {name:?}"));
                    }
                    selected.insert(name);
                }
                // Each index can account for at most one further source
                // name. Which one it selects is resolved against the header.
                let indices = columns.len() - selected.len();
                if let Some(name) = rename
                    .keys()
                    .filter(|name| !selected.contains(name.as_str()))
                    .nth(indices)
                {
                    if indices > 0 {
                        return Err(
                            "convert-records :rename requires more indexed columns than selected"
                                .into(),
                        );
                    }
                    return Err(format!(
                        "convert-records :rename column {name:?} is not selected"
                    ));
                }
            }
        }
        Ok(options)
    }

    // Resolve names once against the original schema. The input order stays
    // intact for reordered JSON objects and for the predicate's view.
    pub fn resolve(self, names: Option<&[String]>) -> Result<Projection, String> {
        let mut ticks = NativeLoop::default();
        let mut indices = None;
        if let Some(columns) = self.columns {
            let mut positions = HashMap::new();
            for (i, name) in names.unwrap_or_default().iter().enumerate() {
                ticks.step()?;
                positions.insert(name.as_str(), i);
            }
            let mut seen = HashSet::new();
            let mut selected = Vec::with_capacity(columns.len());
            for column in columns {
                ticks.step()?;
                let index = if let Some(name) = column.as_str() {
                    positions.get(name).copied()
                } else {
                    column
                        .as_u64()
                        .map(|i| i as usize)
                        .filter(|&i| names.is_none_or(|n| i < n.len()))
                }
                .ok_or_else(|| format!("convert-records record 1: unknown column {column}"))?;
                if !seen.insert(index) {
                    return Err(format!("convert-records duplicate column {column}"));
                }
                selected.push(index);
            }
            indices = Some(selected);
        }
        let output = if let Some(names) = names {
            let mut rename = self.rename.unwrap_or_default();
            let mut output = Vec::new();
            let mut unique = HashSet::new();
            for i in 0..indices.as_ref().map_or(names.len(), Vec::len) {
                ticks.step()?;
                let original = &names[indices.as_ref().map_or(i, |v| v[i])];
                let name = rename.remove(original).unwrap_or_else(|| original.clone());
                if !unique.insert(name.clone()) {
                    return Err(format!(
                        "convert-records record 1: duplicate output name {name:?}"
                    ));
                }
                output.push(name);
            }
            if let Some(name) = rename.keys().next() {
                return Err(format!(
                    "convert-records record 1: :rename column {name:?} is not selected"
                ));
            }
            Some(output)
        } else {
            None
        };
        Ok(Projection { indices, output })
    }
}

pub(super) struct Projection {
    pub indices: Option<Vec<usize>>,
    pub output: Option<Vec<String>>,
}
