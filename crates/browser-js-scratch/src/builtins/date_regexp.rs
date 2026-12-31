//! `Date` and `RegExp` built-ins and regex helpers for `String` methods.

use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::VmError;
use crate::heap::{JsObject, ObjectData};
use crate::regex::RegexMatch;
use crate::value::{ObjId, Value};
use crate::vm::Vm;

use super::{arg, define_method, to_integer};

pub(super) fn install(vm: &mut Vm) {
    install_regexp(vm);
    install_date(vm);
}

// -------------------------------------------------------------------------
// RegExp
// -------------------------------------------------------------------------

fn char_to_byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

pub(super) fn slice_chars(text: &str, start: usize, end: usize) -> String {
    if end <= start {
        return String::new();
    }
    let start_byte = char_to_byte_index(text, start);
    let end_byte = char_to_byte_index(text, end);
    text.get(start_byte..end_byte).unwrap_or("").to_string()
}

pub(super) fn char_len(text: &str) -> usize {
    text.chars().count()
}

pub(super) fn regexp_find(vm: &Vm, id: ObjId, input: &str, from: usize) -> Option<RegexMatch> {
    let (regex, _, _) = vm.regexp_data(id)?;
    regex.find(input, from)
}

pub(super) fn regexp_is_global(vm: &Vm, id: ObjId) -> bool {
    vm.regexp_data(id)
        .map(|(_, global, _)| global)
        .unwrap_or(false)
}

pub(super) fn build_match_array(
    vm: &mut Vm,
    input: &str,
    found: &RegexMatch,
    has_indices: bool,
) -> Result<Value, VmError> {
    let mut elements = Vec::with_capacity(found.captures.len());
    elements.push(Value::string(slice_chars(input, found.start, found.end)));
    for capture in found.captures.iter().skip(1) {
        match capture {
            Some((start, end)) => {
                elements.push(Value::string(slice_chars(input, *start, *end)));
            }
            None => elements.push(Value::Undefined),
        }
    }
    let array = vm.new_array(elements);
    let Some(array_id) = array.as_object() else {
        return Ok(array);
    };
    vm.set_prop_obj(
        array_id,
        &crate::value::PropKey::string("index"),
        Value::Number(found.start as f64),
        false,
    )?;
    vm.set_prop_obj(
        array_id,
        &crate::value::PropKey::string("input"),
        Value::string(input),
        false,
    )?;
    if found.named.is_empty() {
        vm.set_prop_obj(
            array_id,
            &crate::value::PropKey::string("groups"),
            Value::Undefined,
            false,
        )?;
    } else {
        let groups = vm.new_object();
        if let Some(groups_id) = groups.as_object() {
            for (name, capture) in &found.named {
                let value = match capture {
                    Some((start, end)) => Value::string(slice_chars(input, *start, *end)),
                    None => Value::Undefined,
                };
                vm.set_prop_obj(
                    groups_id,
                    &crate::value::PropKey::string(name.as_ref()),
                    value,
                    false,
                )?;
            }
        }
        vm.set_prop_obj(
            array_id,
            &crate::value::PropKey::string("groups"),
            groups,
            false,
        )?;
    }
    if has_indices {
        let mut index_elements = Vec::with_capacity(found.captures.len());
        for capture in &found.captures {
            match capture {
                Some((start, end)) => {
                    let pair = vm.new_array(vec![
                        Value::Number(*start as f64),
                        Value::Number(*end as f64),
                    ]);
                    index_elements.push(pair);
                }
                None => index_elements.push(Value::Undefined),
            }
        }
        let indices = vm.new_array(index_elements);
        if let Some(indices_id) = indices.as_object()
            && !found.named.is_empty()
        {
            let groups_indices = vm.new_object();
            if let Some(groups_id) = groups_indices.as_object() {
                for (name, capture) in &found.named {
                    let value = match capture {
                        Some((start, end)) => vm.new_array(vec![
                            Value::Number(*start as f64),
                            Value::Number(*end as f64),
                        ]),
                        None => Value::Undefined,
                    };
                    vm.set_prop_obj(
                        groups_id,
                        &crate::value::PropKey::string(name.as_ref()),
                        value,
                        false,
                    )?;
                }
            }
            vm.set_prop_obj(
                indices_id,
                &crate::value::PropKey::string("groups"),
                groups_indices,
                false,
            )?;
        }
        vm.set_prop_obj(
            array_id,
            &crate::value::PropKey::string("indices"),
            indices,
            false,
        )?;
    }
    Ok(array)
}

pub(super) fn regexp_set_last_index(vm: &mut Vm, id: ObjId, value: usize) {
    if let Some(object) = vm.heap.get_mut(id) {
        if let ObjectData::RegExp(data) = &mut object.data {
            data.last_index = value;
        }
        object.define_data_str("lastIndex", Value::Number(value as f64), true, false, false);
    }
}

pub(super) fn as_regexp(
    vm: &mut Vm,
    value: &Value,
    flags: Option<&Value>,
) -> Result<ObjId, VmError> {
    let flags_text = match flags {
        Some(flags) if !flags.is_undefined() => Some(vm.coerce_string(flags)?),
        _ => None,
    };
    if let Some(id) = value.as_object()
        && let Some(object) = vm.heap.get(id)
        && let ObjectData::RegExp(data) = &object.data
    {
        if let Some(flags_text) = flags_text {
            let source = data.source.clone();
            let made = vm.make_regexp(&source, &flags_text)?;
            if let Some(made_id) = made.as_object() {
                return Ok(made_id);
            }
        }
        return Ok(id);
    }
    let pattern = if value.is_undefined() {
        String::new()
    } else {
        vm.coerce_string(value)?
    };
    let flags_text = flags_text.unwrap_or_default();
    let made = vm.make_regexp(&pattern, &flags_text)?;
    match made.as_object() {
        Some(id) => Ok(id),
        None => Err(vm.type_error("failed to create regular expression")),
    }
}

fn exec_regexp(vm: &mut Vm, id: ObjId, input: &str) -> Result<Option<Value>, VmError> {
    let Some((regex, global, last_index)) = vm.regexp_data(id) else {
        return Err(vm.type_error("RegExp method called on a non-RegExp"));
    };
    let sticky = regex.sticky;
    let start = if global || sticky { last_index } else { 0 };
    match regex.find(input, start) {
        Some(found) => {
            if global || sticky {
                regexp_set_last_index(vm, id, found.end);
            }
            Ok(Some(build_match_array(
                vm,
                input,
                &found,
                regex.has_indices,
            )?))
        }
        None => {
            if global || sticky {
                regexp_set_last_index(vm, id, 0);
            }
            Ok(None)
        }
    }
}

fn install_regexp(vm: &mut Vm) {
    let proto = vm.regexp_proto;
    define_method(vm, proto, "test", |vm, this, args| {
        let Some(id) = this.as_object() else {
            return Err(vm.type_error("RegExp.prototype.test called on a non-RegExp"));
        };
        let input = vm.coerce_string(&arg(args, 0))?;
        let result = exec_regexp(vm, id, &input)?;
        Ok(Value::Bool(result.is_some()))
    });
    define_method(vm, proto, "exec", |vm, this, args| {
        let Some(id) = this.as_object() else {
            return Err(vm.type_error("RegExp.prototype.exec called on a non-RegExp"));
        };
        let input = vm.coerce_string(&arg(args, 0))?;
        Ok(exec_regexp(vm, id, &input)?.unwrap_or(Value::Null))
    });
    define_method(vm, proto, "toString", |vm, this, _args| {
        let Some(id) = this.as_object() else {
            return Err(vm.type_error("RegExp.prototype.toString called on a non-RegExp"));
        };
        match vm.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::RegExp(data) => {
                    Ok(Value::string(format!("/{}/{}", data.source, data.flags)))
                }
                _ => Ok(Value::string("/(?:)/")),
            },
            None => Ok(Value::string("/(?:)/")),
        }
    });
    let constructor = vm.alloc_native(
        "RegExp",
        |vm, _this, args| {
            let pattern = arg(args, 0);
            let flags = arg(args, 1);
            let flags_opt = if flags.is_undefined() {
                None
            } else {
                Some(flags)
            };
            let id = as_regexp(vm, &pattern, flags_opt.as_ref())?;
            Ok(Value::Object(id))
        },
        true,
    );
    let escape_fn = vm.alloc_native(
        "escape",
        |vm, _this, args| {
            let input = vm.coerce_string(&arg(args, 0))?;
            let mut out = String::new();
            for ch in input.chars() {
                if matches!(
                    ch,
                    '^' | '$'
                        | '\\'
                        | '.'
                        | '*'
                        | '+'
                        | '?'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '|'
                        | '/'
                ) {
                    out.push('\\');
                }
                out.push(ch);
            }
            Ok(Value::string(out))
        },
        false,
    );
    if let Some(object) = vm.heap.get_mut(constructor) {
        object.define_data(
            crate::value::PropKey::string("prototype"),
            Value::Object(proto),
            false,
            false,
            false,
        );
        object.define_data(
            crate::value::PropKey::string("escape"),
            Value::Object(escape_fn),
            true,
            false,
            true,
        );
    }
    vm.define_global("RegExp", Value::Object(constructor), true);
}

// -------------------------------------------------------------------------
// Date
// -------------------------------------------------------------------------

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

struct DateParts {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millisecond: i64,
    weekday: i64,
}

fn date_parts(ms: f64) -> Option<DateParts> {
    if !ms.is_finite() {
        return None;
    }
    let ms = ms.trunc();
    let days = (ms / 86_400_000.0).floor() as i64;
    let mut rem = ms as i64 - days * 86_400_000;
    if rem < 0 {
        rem += 86_400_000;
    }
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600_000;
    rem %= 3_600_000;
    let minute = rem / 60_000;
    rem %= 60_000;
    let second = rem / 1000;
    let millisecond = rem % 1000;
    let weekday = (days + 4).rem_euclid(7);
    Some(DateParts {
        year,
        month,
        day,
        hour,
        minute,
        second,
        millisecond,
        weekday,
    })
}

pub(crate) fn date_to_iso_string(ms: f64) -> String {
    let Some(parts) = date_parts(ms) else {
        return "Invalid Date".to_string();
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        parts.year,
        parts.month,
        parts.day,
        parts.hour,
        parts.minute,
        parts.second,
        parts.millisecond
    )
}

fn make_date(vm: &mut Vm, time: f64) -> Value {
    let id = vm.heap.alloc(JsObject {
        proto: Some(vm.date_proto),
        props: Vec::new(),
        data: ObjectData::Date(time),
    });
    Value::Object(id)
}

fn parse_iso_date(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.len() < 10 {
        return None;
    }
    let bytes = text.as_bytes();
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: i64 = text.get(5..7)?.parse().ok()?;
    let day: i64 = text.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let mut rest = text.get(10..)?;
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut millisecond = 0i64;
    if let Some(stripped) = rest.strip_prefix('T').or_else(|| rest.strip_prefix('t')) {
        rest = stripped;
    } else if let Some(stripped) = rest.strip_prefix(' ') {
        rest = stripped;
    }
    let mut offset_minutes = 0i64;
    if !rest.is_empty() {
        let mut time_part = rest;
        if let Some(stripped) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
            time_part = stripped;
        } else if let Some(index) = rest.rfind(['+', '-']) {
            let (time, zone) = rest.split_at(index);
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            let zone = &zone[1..];
            let mut pieces = zone.split(':');
            let hours: i64 = pieces.next()?.parse().ok()?;
            let minutes: i64 = pieces.next().unwrap_or("0").parse().ok()?;
            offset_minutes = sign * (hours * 60 + minutes);
            time_part = time;
        }
        let mut pieces = time_part.split(':');
        hour = pieces.next()?.parse().ok()?;
        minute = pieces.next()?.parse().ok()?;
        if let Some(seconds) = pieces.next() {
            let mut sec_pieces = seconds.split('.');
            second = sec_pieces.next()?.parse().ok()?;
            if let Some(frac) = sec_pieces.next() {
                let mut millis = String::new();
                for ch in frac.chars().take(3) {
                    if !ch.is_ascii_digit() {
                        return None;
                    }
                    millis.push(ch);
                }
                while millis.len() < 3 {
                    millis.push('0');
                }
                millisecond = millis.parse().ok()?;
            }
        }
        if pieces.next().is_some() {
            return None;
        }
    }
    if hour == 24 && minute == 0 && second == 0 && millisecond == 0 {
        // 24:00 is the start of the next day.
        let days = days_from_civil(year, month, day) + 1;
        let (y, m, d) = civil_from_days(days);
        let ms = days_from_civil(y, m, d) as f64 * 86_400_000.0 - offset_minutes as f64 * 60_000.0;
        return Some(ms);
    }
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=59).contains(&second) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let ms = days as f64 * 86_400_000.0
        + (hour * 3_600_000 + minute * 60_000 + second * 1000 + millisecond) as f64
        - offset_minutes as f64 * 60_000.0;
    Some(ms)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn utc_from_components(vm: &mut Vm, args: &[Value]) -> Result<f64, VmError> {
    let mut values = Vec::with_capacity(args.len());
    for item in args {
        values.push(to_integer(vm, item)?);
    }
    let year = values.first().copied().unwrap_or(0);
    let month0 = values.get(1).copied().unwrap_or(0);
    let day = values.get(2).copied().unwrap_or(1);
    let hour = values.get(3).copied().unwrap_or(0);
    let minute = values.get(4).copied().unwrap_or(0);
    let second = values.get(5).copied().unwrap_or(0);
    let millisecond = values.get(6).copied().unwrap_or(0);
    let total_months = year * 12 + month0;
    let normalized_year = total_months.div_euclid(12);
    let normalized_month = total_months.rem_euclid(12) + 1;
    let days = days_from_civil(normalized_year, normalized_month, 1) + (day - 1);
    let ms = days as f64 * 86_400_000.0
        + hour as f64 * 3_600_000.0
        + minute as f64 * 60_000.0
        + second as f64 * 1000.0
        + millisecond as f64;
    Ok(ms)
}

fn install_date(vm: &mut Vm) {
    let proto = vm.date_proto;
    define_method(vm, proto, "getTime", |vm, this, _args| {
        date_time(vm, &this).map(Value::Number)
    });
    define_method(vm, proto, "valueOf", |vm, this, _args| {
        date_time(vm, &this).map(Value::Number)
    });
    define_method(vm, proto, "toISOString", |vm, this, _args| {
        let time = date_time(vm, &this)?;
        if !time.is_finite() {
            return Err(vm.range_error("Invalid time value"));
        }
        Ok(Value::string(date_to_iso_string(time)))
    });
    define_method(vm, proto, "toString", |vm, this, _args| {
        let time = date_time(vm, &this)?;
        Ok(Value::string(date_to_iso_string(time)))
    });
    define_method(vm, proto, "toUTCString", |vm, this, _args| {
        let time = date_time(vm, &this)?;
        Ok(Value::string(date_to_iso_string(time)))
    });
    define_method(vm, proto, "toJSON", |vm, this, _args| {
        let time = date_time(vm, &this)?;
        if !time.is_finite() {
            return Ok(Value::Null);
        }
        Ok(Value::string(date_to_iso_string(time)))
    });
    define_method(vm, proto, "setTime", |vm, this, args| {
        let time = vm.coerce_number(&arg(args, 0))?;
        let Some(id) = this.as_object() else {
            return Err(vm.type_error("Date.prototype.setTime called on a non-Date"));
        };
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Date(slot) = &mut object.data
        {
            *slot = time;
        }
        Ok(Value::Number(time))
    });
    define_method(vm, proto, "getFullYear", |vm, this, _args| {
        date_part_offset(vm, &this, local_offset_minutes(), |parts| parts.year as f64)
    });
    define_method(vm, proto, "getUTCFullYear", |vm, this, _args| {
        date_part(vm, &this, |parts| parts.year as f64)
    });
    define_method(vm, proto, "getMonth", |vm, this, _args| {
        date_part_offset(vm, &this, local_offset_minutes(), |parts| {
            (parts.month - 1) as f64
        })
    });
    define_method(vm, proto, "getUTCMonth", |vm, this, _args| {
        date_part(vm, &this, |parts| (parts.month - 1) as f64)
    });
    define_method(vm, proto, "getDate", |vm, this, _args| {
        date_part_offset(vm, &this, local_offset_minutes(), |parts| parts.day as f64)
    });
    define_method(vm, proto, "getUTCDate", |vm, this, _args| {
        date_part(vm, &this, |parts| parts.day as f64)
    });
    define_method(vm, proto, "getDay", |vm, this, _args| {
        date_part_offset(vm, &this, local_offset_minutes(), |parts| {
            parts.weekday as f64
        })
    });
    define_method(vm, proto, "getUTCDay", |vm, this, _args| {
        date_part(vm, &this, |parts| parts.weekday as f64)
    });
    define_method(vm, proto, "getHours", |vm, this, _args| {
        date_part_offset(vm, &this, local_offset_minutes(), |parts| parts.hour as f64)
    });
    define_method(vm, proto, "getUTCHours", |vm, this, _args| {
        date_part(vm, &this, |parts| parts.hour as f64)
    });
    define_method(vm, proto, "getMinutes", |vm, this, _args| {
        date_part_offset(vm, &this, local_offset_minutes(), |parts| {
            parts.minute as f64
        })
    });
    define_method(vm, proto, "getUTCMinutes", |vm, this, _args| {
        date_part(vm, &this, |parts| parts.minute as f64)
    });
    define_method(vm, proto, "getSeconds", |vm, this, _args| {
        date_part_offset(vm, &this, local_offset_minutes(), |parts| {
            parts.second as f64
        })
    });
    define_method(vm, proto, "getUTCSeconds", |vm, this, _args| {
        date_part(vm, &this, |parts| parts.second as f64)
    });
    define_method(vm, proto, "getMilliseconds", |vm, this, _args| {
        date_part_offset(vm, &this, local_offset_minutes(), |parts| {
            parts.millisecond as f64
        })
    });
    define_method(vm, proto, "getUTCMilliseconds", |vm, this, _args| {
        date_part(vm, &this, |parts| parts.millisecond as f64)
    });
    define_method(vm, proto, "getTimezoneOffset", |vm, this, _args| {
        let time = date_time(vm, &this)?;
        if time.is_finite() {
            Ok(Value::Number(-local_offset_minutes() as f64))
        } else {
            Ok(Value::Number(f64::NAN))
        }
    });
    define_method(vm, proto, "setMilliseconds", |vm, this, args| {
        let value = to_integer(vm, &arg(args, 0))?;
        mutate_date(vm, &this, local_offset_minutes(), |parts| {
            parts.millisecond = value;
        })
    });
    define_method(vm, proto, "setUTCMilliseconds", |vm, this, args| {
        let value = to_integer(vm, &arg(args, 0))?;
        mutate_date(vm, &this, 0, |parts| {
            parts.millisecond = value;
        })
    });
    define_method(vm, proto, "setSeconds", |vm, this, args| {
        let second = to_integer(vm, &arg(args, 0))?;
        let millisecond = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])?)
        } else {
            None
        };
        mutate_date(vm, &this, local_offset_minutes(), |parts| {
            parts.second = second;
            if let Some(value) = millisecond {
                parts.millisecond = value;
            }
        })
    });
    define_method(vm, proto, "setUTCSeconds", |vm, this, args| {
        let second = to_integer(vm, &arg(args, 0))?;
        let millisecond = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])?)
        } else {
            None
        };
        mutate_date(vm, &this, 0, |parts| {
            parts.second = second;
            if let Some(value) = millisecond {
                parts.millisecond = value;
            }
        })
    });
    define_method(vm, proto, "setMinutes", |vm, this, args| {
        let minute = to_integer(vm, &arg(args, 0))?;
        let second = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])?)
        } else {
            None
        };
        let millisecond = if args.len() > 2 && !args[2].is_undefined() {
            Some(to_integer(vm, &args[2])?)
        } else {
            None
        };
        mutate_date(vm, &this, local_offset_minutes(), |parts| {
            parts.minute = minute;
            if let Some(value) = second {
                parts.second = value;
            }
            if let Some(value) = millisecond {
                parts.millisecond = value;
            }
        })
    });
    define_method(vm, proto, "setUTCMinutes", |vm, this, args| {
        let minute = to_integer(vm, &arg(args, 0))?;
        let second = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])?)
        } else {
            None
        };
        let millisecond = if args.len() > 2 && !args[2].is_undefined() {
            Some(to_integer(vm, &args[2])?)
        } else {
            None
        };
        mutate_date(vm, &this, 0, |parts| {
            parts.minute = minute;
            if let Some(value) = second {
                parts.second = value;
            }
            if let Some(value) = millisecond {
                parts.millisecond = value;
            }
        })
    });
    define_method(vm, proto, "setHours", |vm, this, args| {
        let hour = to_integer(vm, &arg(args, 0))?;
        let minute = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])?)
        } else {
            None
        };
        let second = if args.len() > 2 && !args[2].is_undefined() {
            Some(to_integer(vm, &args[2])?)
        } else {
            None
        };
        let millisecond = if args.len() > 3 && !args[3].is_undefined() {
            Some(to_integer(vm, &args[3])?)
        } else {
            None
        };
        mutate_date(vm, &this, local_offset_minutes(), |parts| {
            parts.hour = hour;
            if let Some(value) = minute {
                parts.minute = value;
            }
            if let Some(value) = second {
                parts.second = value;
            }
            if let Some(value) = millisecond {
                parts.millisecond = value;
            }
        })
    });
    define_method(vm, proto, "setUTCHours", |vm, this, args| {
        let hour = to_integer(vm, &arg(args, 0))?;
        let minute = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])?)
        } else {
            None
        };
        let second = if args.len() > 2 && !args[2].is_undefined() {
            Some(to_integer(vm, &args[2])?)
        } else {
            None
        };
        let millisecond = if args.len() > 3 && !args[3].is_undefined() {
            Some(to_integer(vm, &args[3])?)
        } else {
            None
        };
        mutate_date(vm, &this, 0, |parts| {
            parts.hour = hour;
            if let Some(value) = minute {
                parts.minute = value;
            }
            if let Some(value) = second {
                parts.second = value;
            }
            if let Some(value) = millisecond {
                parts.millisecond = value;
            }
        })
    });
    define_method(vm, proto, "setDate", |vm, this, args| {
        let day = to_integer(vm, &arg(args, 0))?;
        mutate_date(vm, &this, local_offset_minutes(), |parts| {
            parts.day = day;
        })
    });
    define_method(vm, proto, "setUTCDate", |vm, this, args| {
        let day = to_integer(vm, &arg(args, 0))?;
        mutate_date(vm, &this, 0, |parts| {
            parts.day = day;
        })
    });
    define_method(vm, proto, "setMonth", |vm, this, args| {
        let month = to_integer(vm, &arg(args, 0))? + 1;
        let day = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])?)
        } else {
            None
        };
        mutate_date(vm, &this, local_offset_minutes(), |parts| {
            parts.month = month;
            if let Some(value) = day {
                parts.day = value;
            }
        })
    });
    define_method(vm, proto, "setUTCMonth", |vm, this, args| {
        let month = to_integer(vm, &arg(args, 0))? + 1;
        let day = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])?)
        } else {
            None
        };
        mutate_date(vm, &this, 0, |parts| {
            parts.month = month;
            if let Some(value) = day {
                parts.day = value;
            }
        })
    });
    define_method(vm, proto, "setFullYear", |vm, this, args| {
        let year = to_integer(vm, &arg(args, 0))?;
        let month = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])? + 1)
        } else {
            None
        };
        let day = if args.len() > 2 && !args[2].is_undefined() {
            Some(to_integer(vm, &args[2])?)
        } else {
            None
        };
        mutate_date(vm, &this, local_offset_minutes(), |parts| {
            parts.year = year;
            if let Some(value) = month {
                parts.month = value;
            }
            if let Some(value) = day {
                parts.day = value;
            }
        })
    });
    define_method(vm, proto, "setUTCFullYear", |vm, this, args| {
        let year = to_integer(vm, &arg(args, 0))?;
        let month = if args.len() > 1 && !args[1].is_undefined() {
            Some(to_integer(vm, &args[1])? + 1)
        } else {
            None
        };
        let day = if args.len() > 2 && !args[2].is_undefined() {
            Some(to_integer(vm, &args[2])?)
        } else {
            None
        };
        mutate_date(vm, &this, 0, |parts| {
            parts.year = year;
            if let Some(value) = month {
                parts.month = value;
            }
            if let Some(value) = day {
                parts.day = value;
            }
        })
    });

    let constructor = vm.alloc_native(
        "Date",
        |vm, _this, args| {
            if args.is_empty() {
                return Ok(make_date(vm, now_ms()));
            }
            if args.len() == 1 {
                let first = &args[0];
                let time = match first {
                    Value::String(text) => parse_iso_date(text).unwrap_or(f64::NAN),
                    other => vm.coerce_number(other)?,
                };
                return Ok(make_date(vm, time));
            }
            let time = utc_from_components(vm, args)?;
            Ok(make_date(vm, time))
        },
        true,
    );
    if let Some(object) = vm.heap.get_mut(constructor) {
        object.define_data(
            crate::value::PropKey::string("prototype"),
            Value::Object(proto),
            false,
            false,
            false,
        );
    }
    let now_fn = vm.alloc_native(
        "now",
        |_vm, _this, _args| Ok(Value::Number(now_ms())),
        false,
    );
    let parse_fn = vm.alloc_native(
        "parse",
        |vm, _this, args| {
            let text = vm.coerce_string(&arg(args, 0))?;
            Ok(Value::Number(parse_iso_date(&text).unwrap_or(f64::NAN)))
        },
        false,
    );
    let utc_fn = vm.alloc_native(
        "UTC",
        |vm, _this, args| {
            let time = utc_from_components(vm, args)?;
            Ok(Value::Number(time))
        },
        false,
    );
    if let Some(object) = vm.heap.get_mut(constructor) {
        object.define_data(
            crate::value::PropKey::string("now"),
            Value::Object(now_fn),
            true,
            false,
            true,
        );
        object.define_data(
            crate::value::PropKey::string("parse"),
            Value::Object(parse_fn),
            true,
            false,
            true,
        );
        object.define_data(
            crate::value::PropKey::string("UTC"),
            Value::Object(utc_fn),
            true,
            false,
            true,
        );
    }
    vm.define_global("Date", Value::Object(constructor), true);
}

fn date_time(vm: &mut Vm, value: &Value) -> Result<f64, VmError> {
    let Some(id) = value.as_object() else {
        return Err(vm.type_error("Date method called on a non-Date"));
    };
    match vm.heap.get(id) {
        Some(object) => match &object.data {
            ObjectData::Date(time) => Ok(*time),
            _ => Err(vm.type_error("Date method called on a non-Date")),
        },
        None => Err(vm.type_error("invalid Date reference")),
    }
}

fn date_part(
    vm: &mut Vm,
    value: &Value,
    extract: impl Fn(&DateParts) -> f64,
) -> Result<Value, VmError> {
    date_part_offset(vm, value, 0, extract)
}

static LOCAL_OFFSET_MINUTES: LazyLock<i64> = LazyLock::new(|| {
    if let Ok(tz) = std::env::var("TZ")
        && (tz == "UTC" || tz == "GMT")
    {
        return 0;
    }
    if let Ok(output) = std::process::Command::new("date").arg("+%z").output()
        && output.status.success()
        && let Ok(text) = String::from_utf8(output.stdout)
    {
        let text = text.trim();
        if text.len() >= 5 {
            let sign = if text.starts_with('-') { -1 } else { 1 };
            if let (Ok(hours), Ok(minutes)) = (text[1..3].parse::<i64>(), text[3..5].parse::<i64>())
            {
                return sign * (hours * 60 + minutes);
            }
        }
    }
    0
});

fn local_offset_minutes() -> i64 {
    *LOCAL_OFFSET_MINUTES
}

fn date_part_offset(
    vm: &mut Vm,
    value: &Value,
    offset_minutes: i64,
    extract: impl Fn(&DateParts) -> f64,
) -> Result<Value, VmError> {
    let time = date_time(vm, value)?;
    match date_parts(time + offset_minutes as f64 * 60_000.0) {
        Some(parts) => Ok(Value::Number(extract(&parts))),
        None => Ok(Value::Number(f64::NAN)),
    }
}

fn ms_from_parts(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millisecond: i64,
) -> f64 {
    let total_months = year * 12 + (month - 1);
    let normalized_year = total_months.div_euclid(12);
    let normalized_month = total_months.rem_euclid(12) + 1;
    let days = days_from_civil(normalized_year, normalized_month, 1) + (day - 1);
    days as f64 * 86_400_000.0
        + hour as f64 * 3_600_000.0
        + minute as f64 * 60_000.0
        + second as f64 * 1000.0
        + millisecond as f64
}

fn mutate_date(
    vm: &mut Vm,
    value: &Value,
    offset_minutes: i64,
    update: impl FnOnce(&mut DateParts),
) -> Result<Value, VmError> {
    let time = date_time(vm, value)?;
    let local_time = time + offset_minutes as f64 * 60_000.0;
    let Some(mut parts) = date_parts(local_time) else {
        return Ok(Value::Number(f64::NAN));
    };
    update(&mut parts);
    let new_time = ms_from_parts(
        parts.year,
        parts.month,
        parts.day,
        parts.hour,
        parts.minute,
        parts.second,
        parts.millisecond,
    ) - offset_minutes as f64 * 60_000.0;
    if let Some(id) = value.as_object()
        && let Some(object) = vm.heap.get_mut(id)
        && let ObjectData::Date(slot) = &mut object.data
    {
        *slot = new_time;
    }
    Ok(Value::Number(new_time))
}
