//! `JSON.stringify(value)` as V8 prints it, for a value read from a file Node also reads: what the two would
//! print differently (an integer past 2^53, which JavaScript has already rounded) is refused, never written.
use serde_json::Value;
use std::fmt::Write;

/// The text V8 gives `Number#toString` for a finite non-integer double.
fn number_text(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let scientific = format!("{:e}", x.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("a double in scientific form");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exponent.parse::<i32>().expect("an exponent") + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let tail = format!("e{}{}", if e < 0 { '-' } else { '+' }, e.abs());
        if k == 1 {
            format!("{digits}{tail}")
        } else {
            format!("{}.{}{tail}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

fn array_index(key: &str) -> Option<u32> {
    let canonical = key == "0" || (!key.starts_with('0') && !key.is_empty());
    (canonical && key.len() <= 10 && key.bytes().all(|b| b.is_ascii_digit()))
        .then(|| key.parse::<u64>().ok())
        .flatten()
        .filter(|n| *n < u32::MAX as u64)
        .map(|n| n as u32)
}

fn write(value: &Value, out: &mut String) -> Result<(), String> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i.unsigned_abs() > 9_007_199_254_740_991 {
                    return Err("a number beyond 2^53 that JavaScript would round".into());
                }
                write!(out, "{i}").expect("a string");
            } else if let Some(u) = n.as_u64() {
                if u > 9_007_199_254_740_991 {
                    return Err("a number beyond 2^53 that JavaScript would round".into());
                }
                write!(out, "{u}").expect("a string");
            } else {
                let x = n
                    .as_f64()
                    .filter(|x| x.is_finite())
                    .ok_or("a number JavaScript cannot hold")?;
                out.push_str(&number_text(x));
            }
        }
        Value::String(s) => out.push_str(&serde_json::to_string(s).map_err(|e| e.to_string())?),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<(&String, &Value)> = map.iter().collect();
            keys.sort_by_key(|(key, _)| array_index(key).map_or((1u8, 0u32), |n| (0, n)));
            out.push('{');
            for (i, (key, item)) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).map_err(|e| e.to_string())?);
                out.push(':');
                write(item, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

pub fn stringify(value: &Value) -> Result<String, String> {
    let mut out = String::new();
    write(value, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_print_as_v8_prints_them() {
        for (text, printed) in [
            ("1.0", "1"),
            ("1.5", "1.5"),
            ("0.000001", "0.000001"),
            ("1e-7", "1e-7"),
            ("1e21", "1e+21"),
            ("123456789012345680000", "123456789012345680000"),
            ("-0.0", "0"),
            ("1.2345e25", "1.2345e+25"),
            ("100", "100"),
            ("0.1", "0.1"),
            ("1e300", "1e+300"),
            ("5e-324", "5e-324"),
        ] {
            let value: Value = serde_json::from_str(text).unwrap();
            assert_eq!(stringify(&value).unwrap(), printed, "{text}");
        }
        assert!(stringify(&json!(9_007_199_254_740_993u64)).is_err());
    }

    #[test]
    fn integer_keys_come_first_in_ascending_order() {
        let value: Value = serde_json::from_str(r#"{"b":1,"10":2,"2":3,"a":4,"01":5}"#).unwrap();
        assert_eq!(
            stringify(&value).unwrap(),
            r#"{"2":3,"10":2,"b":1,"a":4,"01":5}"#
        );
    }
}
