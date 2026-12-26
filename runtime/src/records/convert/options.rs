mod empty;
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

#[derive(Clone, Copy)]
pub(super) enum Cast {
    Integer,
    Float,
    Boolean,
    String,
}

impl Cast {
    pub fn apply(self, field: &mut Value) -> Result<(), &'static str> {
        let text = field.as_str().ok_or("expected input text")?;
        *field = match self {
            Self::Integer => text
                .parse::<i64>()
                .map(Value::from)
                .map_err(|_| "expected a signed 64-bit integer")?,
            Self::Float => text
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .ok_or("expected a finite float")?,
            Self::Boolean => match text {
                "true" | "1" => Value::Bool(true),
                "false" | "0" => Value::Bool(false),
                _ => return Err("expected true, false, 1 or 0"),
            },
            Self::String => return Ok(()),
        };
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Filter(usize),
    Cast(usize, Cast),
    Transform(usize, usize),
    Compute(usize),
}

#[derive(Default)]
pub(super) struct Options {
    pub header: bool,
    filter: Option<usize>,
    casts: Vec<(Value, Cast)>,
    transforms: Vec<(Value, usize)>,
    computed: Vec<(Option<String>, usize)>,
    columns: Option<Vec<Value>>,
    rename: Option<BTreeMap<String, String>>,
}

impl Options {
    pub fn has_callbacks(&self) -> bool {
        self.filter.is_some() || !self.transforms.is_empty() || !self.computed.is_empty()
    }

    pub fn parse(args: &[Argument<'_>]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut iter = args.iter().enumerate().skip(4);
        let mut ticks = NativeLoop::default();
        let mut computed_names = HashSet::new();
        let mut cast_columns = HashSet::new();
        while let Some((_, key)) = iter.next() {
            ticks.step()?;
            match key {
                Argument::Keyword(op @ ("cast" | "transform")) => {
                    let column = match iter.next() {
                        Some((_, Argument::Text(name))) if !name.is_empty() => {
                            crate::json::check_string(name)?;
                            Value::from(*name)
                        }
                        Some((_, Argument::Data(n)))
                            if n.as_u64().and_then(|i| usize::try_from(i).ok()).is_some() =>
                        {
                            n.clone()
                        }
                        _ => {
                            return Err(format!(
                                "convert-records :{op} requires a column name or non-negative index"
                            ));
                        }
                    };
                    if *op == "cast" {
                        let kind = match iter.next() {
                            Some((_, Argument::Keyword("integer" | "int"))) => Cast::Integer,
                            Some((_, Argument::Keyword("float"))) => Cast::Float,
                            Some((_, Argument::Keyword("boolean" | "bool"))) => Cast::Boolean,
                            Some((_, Argument::Keyword("string"))) => Cast::String,
                            _ => return Err("convert-records :cast expects :integer, :float, :boolean or :string".into()),
                        };
                        if !cast_columns.insert(column.clone()) {
                            return Err(format!("convert-records duplicate :cast column {column}"));
                        }
                        options.casts.push((column, kind));
                    } else {
                        let Some((index, Argument::Function)) = iter.next() else {
                            return Err("convert-records :transform requires a function".into());
                        };
                        options.transforms.push((column, index));
                    }
                }
                Argument::Keyword("compute") => {
                    let name =
                        match iter.next() {
                            Some((_, Argument::Text(name))) if !name.is_empty() => {
                                crate::json::check_string(name)?;
                                if !computed_names.insert(*name) {
                                    return Err(format!(
                                        "convert-records duplicate computed column {name:?}"
                                    ));
                                }
                                Some((*name).to_owned())
                            }
                            Some((_, Argument::Keyword("append"))) => None,
                            _ => return Err(
                                "convert-records :compute requires a new column name or :append"
                                    .into(),
                            ),
                        };
                    let Some((index, Argument::Function)) = iter.next() else {
                        return Err("convert-records :compute requires a function".into());
                    };
                    options.computed.push((name, index));
                }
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
                        "convert-records expects :header, :columns, :rename, :filter, :cast, :transform or :compute".into(),
                    );
                }
            }
        }
        if options
            .computed
            .iter()
            .any(|(name, _)| name.is_some() != options.header)
        {
            return Err(
                "convert-records :compute requires a name with :header or :append without it"
                    .into(),
            );
        }
        if !options.header
            && (options.rename.is_some()
                || options.casts.iter().any(|(v, _)| v.is_string())
                || options.transforms.iter().any(|(v, _)| v.is_string())
                || options.columns.iter().flatten().any(Value::is_string))
        {
            return Err("convert-records named columns and :rename require :header".into());
        }
        // An empty input has no schema to resolve. Reject conflicts that
        // can be determined from the options alone before opening any file.
        for column in options.input_columns() {
            ticks.step()?;
            if column
                .as_str()
                .is_some_and(|name| computed_names.contains(name))
            {
                return Err(format!(
                    "convert-records expected an input column, got computed column {column}"
                ));
            }
        }
        if let Some(rename) = &options.rename {
            let mut targets = HashSet::new();
            for name in rename.values() {
                ticks.step()?;
                if !targets.insert(name.as_str()) {
                    return Err(format!("convert-records duplicate output name {name:?}"));
                }
            }
            if options.columns.is_none() {
                for name in computed_names
                    .into_iter()
                    .chain(options.input_columns().filter_map(Value::as_str))
                {
                    ticks.step()?;
                    if !rename.contains_key(name) && targets.contains(name) {
                        return Err(format!("convert-records duplicate output name {name:?}"));
                    }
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

    fn input_columns(&self) -> impl Iterator<Item = &Value> {
        self.casts
            .iter()
            .map(|(c, _)| c)
            .chain(self.transforms.iter().map(|(c, _)| c))
    }

    // Resolve casts and cell callbacks against the input schema. Only the
    // final projection can reference computed columns.
    pub fn resolve(self, input: Option<&[String]>) -> Result<Projection, String> {
        let mut ticks = NativeLoop::default();
        let mut positions = HashMap::new();
        for (i, name) in input.unwrap_or_default().iter().enumerate() {
            ticks.step()?;
            positions.insert(name.as_str(), i);
        }
        let mut actions = Vec::new();
        if let Some(index) = self.filter {
            actions.push(Action::Filter(index));
        }
        let mut cast_indices = HashSet::new();
        for (column, kind) in self.casts {
            ticks.step()?;
            let index = resolve_column(&column, &positions, self.header)?;
            if !cast_indices.insert(index) {
                return Err(format!("convert-records duplicate :cast column {column}"));
            }
            actions.push(Action::Cast(index, kind));
        }
        for (column, callback) in self.transforms {
            ticks.step()?;
            actions.push(Action::Transform(
                resolve_column(&column, &positions, self.header)?,
                callback,
            ));
        }
        let mut names = input.map(<[String]>::to_vec);
        for (name, callback) in &self.computed {
            ticks.step()?;
            if let (Some(names), Some(name)) = (&mut names, name) {
                if positions.insert(name.as_str(), names.len()).is_some() {
                    return Err(format!(
                        "convert-records record 1: duplicate computed column {name:?}"
                    ));
                }
                names.push(name.clone());
            }
            actions.push(Action::Compute(*callback));
        }
        let mut indices = None;
        if let Some(columns) = self.columns {
            let mut seen = HashSet::new();
            let mut selected = Vec::with_capacity(columns.len());
            for column in columns {
                ticks.step()?;
                let index = resolve_column(&column, &positions, self.header)?;
                if !seen.insert(index) {
                    return Err(format!("convert-records duplicate column {column}"));
                }
                selected.push(index);
            }
            indices = Some(selected);
        }
        let output = if let Some(names) = &names {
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
        Ok(Projection {
            indices,
            output,
            names,
            actions,
            appended: self.computed.len(),
        })
    }
}

fn resolve_column(
    column: &Value,
    positions: &HashMap<&str, usize>,
    header: bool,
) -> Result<usize, String> {
    if let Some(name) = column.as_str() {
        positions.get(name).copied()
    } else {
        column
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .filter(|&i| !header || i < positions.len())
    }
    .ok_or_else(|| format!("convert-records record 1: unknown column {column}"))
}

pub(super) struct Projection {
    pub names: Option<Vec<String>>,
    pub actions: Vec<Action>,
    pub appended: usize,
    pub indices: Option<Vec<usize>>,
    pub output: Option<Vec<String>>,
}
