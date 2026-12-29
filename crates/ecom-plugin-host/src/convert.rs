//! Converts between JSON and component values using the export's own types.

use crate::error::HostError;
use serde_json::{Map, Value};
use wasmtime::component::{Type, Val};

fn mismatch(expected: &str) -> HostError {
    HostError::new("invalid", format!("provider payload expects {expected}"))
}

fn field<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    object
        .get(&name.replace('-', "_"))
        .or_else(|| object.get(name))
}

fn case<'a>(mut names: impl Iterator<Item = &'a str>, wanted: &str) -> Option<&'a str> {
    let wanted = wanted.replace('_', "-");
    names.find(|name| *name == wanted)
}

fn int<T: TryFrom<i128>>(value: &Value) -> Result<T, HostError> {
    let number = value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
        .ok_or_else(|| mismatch("an integer"))?;
    T::try_from(number).map_err(|_| mismatch("an integer in range"))
}

/// Nested `binding` fields, as delivery rate requests carry, are always the call's binding.
pub(crate) fn to_val(ty: &Type, value: &Value, binding: &Val) -> Result<Val, HostError> {
    Ok(match ty {
        Type::Bool => Val::Bool(value.as_bool().ok_or_else(|| mismatch("a boolean"))?),
        Type::S8 => Val::S8(int(value)?),
        Type::U8 => Val::U8(int(value)?),
        Type::S16 => Val::S16(int(value)?),
        Type::U16 => Val::U16(int(value)?),
        Type::S32 => Val::S32(int(value)?),
        Type::S64 => Val::S64(int(value)?),
        Type::U32 => Val::U32(int(value)?),
        Type::U64 => Val::U64(int(value)?),
        Type::Float32 => Val::Float32(value.as_f64().ok_or_else(|| mismatch("a number"))? as f32),
        Type::Float64 => Val::Float64(value.as_f64().ok_or_else(|| mismatch("a number"))?),
        Type::Char => {
            let mut chars = value.as_str().unwrap_or_default().chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Val::Char(c),
                _ => return Err(mismatch("a character")),
            }
        }
        Type::String => Val::String(match value {
            Value::String(text) => text.clone(),
            // `json` fields accept a JSON value and receive its text.
            Value::Object(_) | Value::Array(_) => value.to_string(),
            _ => return Err(mismatch("a string")),
        }),
        Type::List(list) => {
            let item = list.ty();
            match value {
                Value::Array(items) => Val::List(
                    items
                        .iter()
                        .map(|entry| to_val(&item, entry, binding))
                        .collect::<Result<_, _>>()?,
                ),
                Value::String(text) if matches!(item, Type::U8) => {
                    Val::List(text.bytes().map(Val::U8).collect())
                }
                Value::Object(pairs) if is_kv(&item) => Val::List(
                    pairs
                        .iter()
                        .map(|(k, v)| {
                            let v = v.as_str().ok_or_else(|| mismatch("string pairs"))?;
                            Ok(Val::Tuple(vec![
                                Val::String(k.clone()),
                                Val::String(v.into()),
                            ]))
                        })
                        .collect::<Result<_, HostError>>()?,
                ),
                _ => return Err(mismatch("a list")),
            }
        }
        Type::Record(record) => {
            let object = value.as_object().ok_or_else(|| mismatch("an object"))?;
            let mut fields = Vec::new();
            for f in record.fields() {
                let converted = match field(object, f.name) {
                    Some(inner) if f.name == "binding" => {
                        if to_val(&f.ty, inner, binding)? != *binding {
                            return Err(HostError::new(
                                "invalid",
                                "nested binding differs from the call's binding",
                            ));
                        }
                        binding.clone()
                    }
                    Some(inner) => to_val(&f.ty, inner, binding).map_err(|err| {
                        HostError::new(err.code, format!("{}: {}", f.name, err.message))
                    })?,
                    None if f.name == "binding" => binding.clone(),
                    None if matches!(f.ty, Type::Option(_)) => Val::Option(None),
                    None => {
                        return Err(HostError::new(
                            "invalid",
                            format!("provider payload is missing {}", f.name),
                        ));
                    }
                };
                fields.push((f.name.to_string(), converted));
            }
            Val::Record(fields)
        }
        Type::Tuple(tuple) => {
            let items = value
                .as_array()
                .filter(|items| items.len() == tuple.types().len())
                .ok_or_else(|| mismatch("a tuple"))?;
            Val::Tuple(
                tuple
                    .types()
                    .zip(items)
                    .map(|(ty, item)| to_val(&ty, item, binding))
                    .collect::<Result<_, _>>()?,
            )
        }
        Type::Variant(variant) => {
            let (wanted, payload) = match value {
                Value::String(name) => (name.as_str(), None),
                Value::Object(object) if object.len() == 1 => {
                    let (name, payload) = object.iter().next().expect("one entry");
                    (name.as_str(), Some(payload))
                }
                _ => return Err(mismatch("a variant")),
            };
            let wanted = wanted.replace('_', "-");
            let found = variant
                .cases()
                .find(|c| c.name == wanted)
                .ok_or_else(|| mismatch("a known variant case"))?;
            let payload = match (found.ty, payload) {
                (Some(ty), Some(payload)) => Some(Box::new(to_val(&ty, payload, binding)?)),
                (None, None) => None,
                _ => return Err(mismatch("a matching variant payload")),
            };
            Val::Variant(found.name.to_string(), payload)
        }
        Type::Enum(names) => {
            let wanted = value.as_str().ok_or_else(|| mismatch("an enum name"))?;
            Val::Enum(
                case(names.names(), wanted)
                    .ok_or_else(|| mismatch("a known enum name"))?
                    .to_string(),
            )
        }
        Type::Option(option) => Val::Option(match value {
            Value::Null => None,
            inner => Some(Box::new(to_val(&option.ty(), inner, binding)?)),
        }),
        Type::Flags(flags) => Val::Flags(
            value
                .as_array()
                .ok_or_else(|| mismatch("a list of flags"))?
                .iter()
                .map(|flag| {
                    flag.as_str()
                        .and_then(|name| case(flags.names(), name))
                        .map(str::to_string)
                        .ok_or_else(|| mismatch("a known flag"))
                })
                .collect::<Result<_, _>>()?,
        ),
        _ => return Err(mismatch("a supported type")),
    })
}

fn is_kv(item: &Type) -> bool {
    matches!(item, Type::Tuple(tuple)
        if tuple.types().len() == 2 && tuple.types().all(|ty| matches!(ty, Type::String)))
}

pub(crate) fn to_json(value: &Val) -> Value {
    match value {
        Val::Bool(flag) => Value::Bool(*flag),
        Val::S8(n) => (*n).into(),
        Val::U8(n) => (*n).into(),
        Val::S16(n) => (*n).into(),
        Val::U16(n) => (*n).into(),
        Val::S32(n) => (*n).into(),
        Val::U32(n) => (*n).into(),
        Val::S64(n) => (*n).into(),
        Val::U64(n) => (*n).into(),
        Val::Float32(n) => f64::from(*n).into(),
        Val::Float64(n) => (*n).into(),
        Val::Char(c) => c.to_string().into(),
        Val::String(text) | Val::Enum(text) => Value::String(text.clone()),
        Val::List(items) | Val::Tuple(items) | Val::FixedLengthList(items) => {
            Value::Array(items.iter().map(to_json).collect())
        }
        Val::Map(pairs) => Value::Array(
            pairs
                .iter()
                .map(|(k, v)| Value::Array(vec![to_json(k), to_json(v)]))
                .collect(),
        ),
        Val::Record(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, inner)| (name.replace('-', "_"), to_json(inner)))
                .collect(),
        ),
        Val::Variant(name, None) => Value::String(name.clone()),
        Val::Variant(name, Some(inner)) => {
            Value::Object(Map::from_iter([(name.clone(), to_json(inner))]))
        }
        Val::Option(inner) => inner.as_deref().map(to_json).unwrap_or(Value::Null),
        Val::Result(result) => {
            let (key, inner) = match result {
                Ok(inner) => ("ok", inner),
                Err(inner) => ("err", inner),
            };
            let inner = inner.as_deref().map(to_json).unwrap_or(Value::Null);
            Value::Object(Map::from_iter([(key.to_string(), inner)]))
        }
        Val::Flags(flags) => flags.clone().into(),
        _ => Value::Null,
    }
}

/// Maps a guest `plugin-error` onto a host error that keeps its kind.
pub(crate) fn plugin_error(value: &Val, redact: &dyn Fn(String) -> String) -> HostError {
    fn scrub(value: Value, redact: &dyn Fn(String) -> String) -> Value {
        match value {
            Value::String(text) => Value::String(redact(text)),
            Value::Array(items) => items.into_iter().map(|v| scrub(v, redact)).collect(),
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| (k, scrub(v, redact)))
                    .collect(),
            ),
            other => other,
        }
    }
    let Val::Variant(kind, payload) = value else {
        return HostError::new("plugin_unavailable", "unexpected provider error");
    };
    let code = match kind.as_str() {
        "invalid" => "invalid",
        "refused" => "refused",
        "unavailable" => "unavailable",
        "rate-limited" => "rate_limited",
        "ambiguous" => "ambiguous",
        "unsupported" => "unsupported",
        "internal" => "internal",
        _ => "plugin_unavailable",
    };
    let message = match payload.as_deref().map(|v| scrub(to_json(v), redact)) {
        Some(Value::String(text)) => text,
        Some(other) => other.to_string(),
        None => code.to_string(),
    };
    HostError::new(code, message)
}

pub(crate) fn argument<'a>(
    payload: &'a Value,
    name: &str,
    ty: &Type,
) -> Result<&'a Value, HostError> {
    match payload.as_object().and_then(|object| field(object, name)) {
        Some(value) => Ok(value),
        None if matches!(ty, Type::Option(_)) => Ok(&Value::Null),
        None => Err(HostError::new(
            "invalid",
            format!("provider payload is missing {name}"),
        )),
    }
}
