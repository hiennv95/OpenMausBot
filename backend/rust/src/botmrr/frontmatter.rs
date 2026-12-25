use super::PreviewError;
use saphyr_parser::{Event, Parser, ScalarStyle};
use serde_json::{Map, Number, Value};

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 32_768;

pub(crate) fn read(text: &str) -> Result<Map<String, Value>, PreviewError> {
    read_yaml(block(text)?).map_err(|error| match error {
        PreviewError::Invalid => {
            PreviewError::Refused("This Markdown has invalid YAML frontmatter".into())
        }
        other => other,
    })
}

pub(super) fn read_legacy(text: &str) -> Result<Map<String, Value>, PreviewError> {
    if block(text).is_err() {
        return Err(PreviewError::Refused(
            "This Markdown is missing YAML frontmatter".into(),
        ));
    }
    read(text)
}

pub(crate) fn block(text: &str) -> Result<&str, PreviewError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (opening, remaining) = text.split_once('\n').ok_or(PreviewError::Invalid)?;
    if opening.trim_end_matches('\r') != "---" {
        return Err(PreviewError::Invalid);
    }
    let mut offset = 0;
    for line in remaining.split_inclusive('\n') {
        if line.trim_end_matches('\n').trim_end_matches('\r') == "---" {
            return Ok(&remaining[..offset]);
        }
        offset += line.len();
    }
    Err(PreviewError::Invalid)
}

fn read_yaml(text: &str) -> Result<Map<String, Value>, PreviewError> {
    let mut parser = Parser::new_from_str(text);
    let mut nodes = MAX_NODES;
    if !matches!(next(&mut parser)?, Event::StreamStart)
        || !matches!(next(&mut parser)?, Event::DocumentStart(_))
    {
        return Err(PreviewError::Invalid);
    }
    let Value::Object(document) = node(&mut parser, 0, &mut nodes)? else {
        return Err(PreviewError::Invalid);
    };
    if !matches!(next(&mut parser)?, Event::DocumentEnd)
        || !matches!(next(&mut parser)?, Event::StreamEnd)
    {
        return Err(PreviewError::Invalid);
    }
    Ok(document)
}

fn next<'i, I: saphyr_parser::Input>(
    parser: &mut Parser<'i, I>,
) -> Result<Event<'i>, PreviewError> {
    parser
        .next_event()
        .and_then(Result::ok)
        .map(|(event, _)| event)
        .ok_or(PreviewError::Invalid)
}

fn node<'i, I: saphyr_parser::Input>(
    parser: &mut Parser<'i, I>,
    depth: usize,
    budget: &mut usize,
) -> Result<Value, PreviewError> {
    take_node(depth, budget)?;
    match next(parser)? {
        Event::Scalar(value, style, _, None) => Ok(scalar(value.into_owned(), style)),
        Event::SequenceStart(_, None) => {
            let mut values = Vec::new();
            while !matches!(parser.peek(), Some(Ok((Event::SequenceEnd, _)))) {
                values.push(node(parser, depth + 1, budget)?);
            }
            next(parser)?;
            Ok(Value::Array(values))
        }
        Event::MappingStart(_, None) => {
            let mut values = Map::new();
            while !matches!(parser.peek(), Some(Ok((Event::MappingEnd, _)))) {
                take_node(depth + 1, budget)?;
                let Event::Scalar(key, _, _, None) = next(parser)? else {
                    return Err(PreviewError::Invalid);
                };
                if values.contains_key(key.as_ref())
                    || key == omb_backend::json_input::RAW_VALUE_KEY
                {
                    return Err(PreviewError::Invalid);
                }
                values.insert(key.into_owned(), node(parser, depth + 1, budget)?);
            }
            next(parser)?;
            Ok(Value::Object(values))
        }
        _ => Err(PreviewError::Invalid),
    }
}

fn take_node(depth: usize, budget: &mut usize) -> Result<(), PreviewError> {
    if depth > MAX_DEPTH || *budget == 0 {
        return Err(PreviewError::TooLarge);
    }
    *budget -= 1;
    Ok(())
}

fn scalar(value: String, style: ScalarStyle) -> Value {
    if style != ScalarStyle::Plain {
        return Value::String(value);
    }
    match value.as_str() {
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        value
            if value.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.')) =>
        {
            let integer = value
                .parse::<i64>()
                .ok()
                .or_else(|| {
                    value
                        .strip_prefix("0x")
                        .and_then(|s| i64::from_str_radix(s, 16).ok())
                })
                .or_else(|| {
                    value
                        .strip_prefix("0o")
                        .and_then(|s| i64::from_str_radix(s, 8).ok())
                });
            integer
                .map(Number::from)
                .or_else(|| value.parse::<f64>().ok().and_then(Number::from_f64))
                .map_or_else(|| Value::String(value.to_owned()), Value::Number)
        }
        _ => Value::String(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn block_extraction_requires_both_fences() {
        assert_eq!(block("---\na: 1\n---\nbody").unwrap(), "a: 1\n");
        assert_eq!(block("\u{feff}---\na: 1\n---\n").unwrap(), "a: 1\n");
        assert!(block("---").is_err());
        assert!(block("no fence\n---\n").is_err());
        assert!(block("---\na: 1\n").is_err());
        assert!(block("").is_err());
    }

    #[test]
    fn scalars_sequences_and_nested_maps_convert() {
        let parsed = read(
            "---\nt: true\nf: False\nn: ~\nhex: 0x10\noct: 0o17\nfloat: 1.5\nexp: 1e3\nbad: 1.2.3\nquoted: '7'\nlist: [1, two]\ninner:\n  k: v\n---\n",
        )
        .unwrap();
        assert_eq!(parsed["t"], json!(true));
        assert_eq!(parsed["f"], json!(false));
        assert_eq!(parsed["n"], Value::Null);
        assert_eq!(parsed["hex"], json!(16));
        assert_eq!(parsed["oct"], json!(15));
        assert_eq!(parsed["float"], json!(1.5));
        assert_eq!(parsed["exp"], json!(1000.0));
        assert_eq!(parsed["bad"], json!("1.2.3"));
        assert_eq!(parsed["quoted"], json!("7"));
        assert_eq!(parsed["list"], json!([1, "two"]));
        assert_eq!(parsed["inner"], json!({ "k": "v" }));
    }

    #[test]
    fn a_key_serde_json_reserves_is_refused() {
        let key = "$serde_json::private::RawValue";
        assert!(read(&format!("---\n'{key}': 1\n---\n")).is_err());
        assert!(read(&format!("---\nouter:\n  '{key}': x\n---\n")).is_err());
    }

    #[test]
    fn malformed_documents_fail() {
        assert!(read("---\n- 1\n- 2\n---\n").is_err());
        assert!(read("---\na: 1\na: 2\n---\n").is_err());
        assert!(read("---\na: [1,\n---\n").is_err());
        let mut deep = String::from("v: 1");
        for _ in 0..40 {
            deep = format!("k:\n  {}", deep.replace('\n', "\n  "));
        }
        assert!(matches!(
            read(&format!("---\n{deep}\n---\n")),
            Err(PreviewError::TooLarge)
        ));
    }
}
