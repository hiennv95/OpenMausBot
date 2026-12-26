//! Pinned Node's `server/data/sql-statements.ts`, `identifiers.ts` and the `classifySql`/`gateSql` judge from
//! `tools.ts`: a statement is judged by its verb (and the verb after a CTE list), never by running it.

use super::DataError;
use super::load::LoadScope;
use serde_json::Value;
use std::path::{Component, Path};

pub(super) fn resolve_file_arguments(node: &mut Value, scope: &LoadScope) -> bool {
    let mut changed = false;
    if node["type"] == "TABLE_FUNCTION" {
        let function = &mut node["function"];
        if matches!(
            function["function_name"].as_str(),
            Some(
                "read_csv"
                    | "read_csv_auto"
                    | "read_json"
                    | "read_json_auto"
                    | "read_ndjson"
                    | "read_ndjson_auto"
                    | "read_parquet"
                    | "parquet_scan"
            )
        ) && let Some(argument) = function
            .get_mut("children")
            .and_then(|args| args.get_mut(0))
        {
            if argument["function_name"] == "list_value" {
                if let Some(paths) = argument["children"].as_array_mut() {
                    for path in paths {
                        changed |= resolve_file_literal(path, scope);
                    }
                }
            } else {
                changed = resolve_file_literal(argument, scope);
            }
        }
    }
    match node {
        Value::Array(children) => {
            for child in children {
                changed |= resolve_file_arguments(child, scope);
            }
        }
        Value::Object(fields) => {
            for child in fields.values_mut() {
                changed |= resolve_file_arguments(child, scope);
            }
        }
        _ => {}
    }
    changed
}

fn resolve_file_literal(node: &mut Value, scope: &LoadScope) -> bool {
    if node["class"] != "CONSTANT" {
        return false;
    }
    let value = &mut node["value"]["value"];
    let Some(source) = value.as_str() else {
        return false;
    };
    let path = Path::new(source);
    if source.is_empty()
        || source.contains("://")
        || source.contains(['*', '?', '[', ']'])
        || path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
    {
        return false;
    }
    let Ok(file) = scope.cwd.join(path).canonicalize() else {
        return false;
    };
    if scope.roots.contains(&file)
        && let Some(file) = file.to_str()
    {
        *value = Value::String(file.to_owned());
        return true;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Word,
    Ident,
    Punct,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub text: String,
    pub raw: String,
}

fn invalid(message: &str) -> DataError {
    DataError::new("invalid_input", message)
}

/// JavaScript's `\s`.
fn js_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn word_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch >= '\u{80}'
}

fn word_part(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' || ch == '.' || ch >= '\u{80}'
}

/// `[\w\u0080-\uffff]`.
fn dollar_tag_part(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch >= '\u{80}'
}

/// The top-level tokens of the one statement in `sql`, and where it ends (a char index): a second statement is refused.
pub fn single_statement(sql: &str) -> Result<(Vec<Token>, usize), DataError> {
    let chars: Vec<char> = sql.chars().collect();
    let n = chars.len();
    let mut tokens = Vec::new();
    let mut statements = 1;
    let mut ended = false;
    let mut depth = 0usize;
    let mut i = 0;
    let mut end = n;
    let push =
        |tokens: &mut Vec<Token>, depth: usize, kind: TokenKind, raw: String, text: String| {
            if depth == 0 {
                tokens.push(Token { kind, text, raw });
            }
        };
    while i < n {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();
        if ch == '-' && next == Some('-') {
            i = match chars[i..].iter().position(|c| *c == '\n' || *c == '\r') {
                Some(offset) => i + offset + 1,
                None => n,
            };
            continue;
        }
        if ch == '/' && next == Some('*') {
            i = block_comment_end(&chars, i)?;
            continue;
        }
        if ch == ';' {
            end = end.min(i);
            ended = true;
            i += 1;
            continue;
        }
        if ended && !js_space(ch) {
            statements += 1;
            ended = false;
        }
        if ch == '\'' {
            push(
                &mut tokens,
                depth,
                TokenKind::Word,
                "'…'".into(),
                "'…'".into(),
            );
            i = string_end(&chars, i)?;
            continue;
        }
        if ch == '$'
            && let Some(open) = dollar_delimiter(&chars, i)
        {
            let after = i + open.len();
            match find(&chars, &open, after) {
                Some(close) => {
                    push(
                        &mut tokens,
                        depth,
                        TokenKind::Word,
                        "'…'".into(),
                        "'…'".into(),
                    );
                    i = close + open.len();
                    continue;
                }
                None => return Err(invalid("Unterminated dollar-quoted string.")),
            }
        }
        if ch == '"' {
            let mut j = i + 1;
            loop {
                let Some(q) = (j..n).find(|&k| chars[k] == '"') else {
                    return Err(invalid("Unterminated quoted identifier."));
                };
                if chars.get(q + 1) == Some(&'"') {
                    j = q + 2;
                    continue;
                }
                j = q + 1;
                break;
            }
            let raw: String = chars[i..j].iter().collect();
            push(&mut tokens, depth, TokenKind::Ident, raw.clone(), raw);
            i = j;
            continue;
        }
        if ch == '(' {
            push(
                &mut tokens,
                depth,
                TokenKind::Block,
                "(…)".into(),
                "(…)".into(),
            );
            depth += 1;
            i += 1;
            continue;
        }
        if ch == ')' {
            depth = depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if word_start(ch) {
            let mut j = i + 1;
            while j < n && word_part(chars[j]) {
                j += 1;
            }
            let raw: String = chars[i..j].iter().collect();
            let text = raw.to_uppercase();
            push(&mut tokens, depth, TokenKind::Word, raw, text);
            i = j;
            continue;
        }
        if ch == ',' {
            push(&mut tokens, depth, TokenKind::Punct, ",".into(), ",".into());
            i += 1;
            continue;
        }
        i += 1;
    }
    if statements > 1 {
        return Err(invalid("One statement per call.")
            .with_hint("Send each statement in its own data_sql call."));
    }
    Ok((tokens, end))
}

fn dollar_delimiter(chars: &[char], i: usize) -> Option<Vec<char>> {
    let mut j = i + 1;
    if chars.get(j).is_some_and(|c| word_start(*c)) {
        j += 1;
        while chars.get(j).is_some_and(|c| dollar_tag_part(*c)) {
            j += 1;
        }
    }
    (chars.get(j) == Some(&'$')).then(|| chars[i..=j].to_vec())
}

fn find(chars: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || from > chars.len() {
        return None;
    }
    (from..=chars.len().saturating_sub(needle.len())).find(|&k| chars[k..].starts_with(needle))
}

/// DuckDB 1.5 nests block comments: `/* a /* b */ c */` is one comment.
fn block_comment_end(chars: &[char], start: usize) -> Result<usize, DataError> {
    let mut depth = 0i64;
    let mut i = start;
    while i + 1 < chars.len() {
        if chars[i] == '/' && chars[i + 1] == '*' {
            depth += 1;
            i += 2;
            continue;
        }
        if chars[i] == '*' && chars[i + 1] == '/' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return Ok(i);
            }
            continue;
        }
        i += 1;
    }
    Err(invalid("Unterminated comment."))
}

fn ident_letter(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch == '$' || ch >= '\u{80}'
}

/// DuckDB 1.5 reads backslash escapes in E'…' unless the E ends an identifier; after a digit the E may end a number.
fn string_end(chars: &[char], quote: usize) -> Result<usize, DataError> {
    let before_quote = quote.checked_sub(1).map(|k| chars[k]);
    if !matches!(before_quote, Some('e' | 'E')) {
        return literal_end(chars, quote, false);
    }
    let before = quote.checked_sub(2).map(|k| chars[k]);
    if !before.is_some_and(|c| c.is_ascii_digit()) {
        return literal_end(chars, quote, !before.is_some_and(ident_letter));
    }
    let end = literal_end(chars, quote, false)?;
    if end != literal_end(chars, quote, true)? {
        return Err(invalid(
            "Put a space before E'…' so the string reads one way.",
        ));
    }
    Ok(end)
}

/// `/[ \t\f]*(?:--[^\n\r]*)?[\n\r](?:[ \t\n\r\f]|--[^\n\r]*[\n\r])*'/y`: where the continued literal's quote is.
fn string_continues(chars: &[char], start: usize) -> Option<usize> {
    let newline = |c: char| c == '\n' || c == '\r';
    let mut k = start;
    while chars
        .get(k)
        .is_some_and(|c| matches!(c, ' ' | '\t' | '\u{0c}'))
    {
        k += 1;
    }
    if chars.get(k) == Some(&'-') && chars.get(k + 1) == Some(&'-') {
        k += 2;
        while chars.get(k).is_some_and(|c| !newline(*c)) {
            k += 1;
        }
    }
    if !chars.get(k).is_some_and(|c| newline(*c)) {
        return None;
    }
    k += 1;
    loop {
        match chars.get(k) {
            Some(' ' | '\t' | '\n' | '\r' | '\u{0c}') => k += 1,
            Some('-') if chars.get(k + 1) == Some(&'-') => {
                let mut m = k + 2;
                while chars.get(m).is_some_and(|c| !newline(*c)) {
                    m += 1;
                }
                if chars.get(m).is_some_and(|c| newline(*c)) {
                    k = m + 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    (chars.get(k) == Some(&'\'')).then_some(k)
}

/// DuckDB 1.5 joins 'a' and 'b' separated by a line break into one literal that keeps the first one's escapes.
fn literal_end(chars: &[char], quote: usize, escapes: bool) -> Result<usize, DataError> {
    let mut j = quote + 1;
    while j < chars.len() {
        if escapes && chars[j] == '\\' {
            j += 2;
            continue;
        }
        if chars[j] != '\'' {
            j += 1;
            continue;
        }
        if chars.get(j + 1) == Some(&'\'') {
            j += 2;
            continue;
        }
        match string_continues(chars, j + 1) {
            None => return Ok(j + 1),
            Some(next_quote) => j = next_quote + 1,
        }
    }
    Err(invalid("Unterminated string literal."))
}

/// `(<statement>\n)`: the one statement without its terminator, as a relation.
pub fn query_relation(sql: &str) -> Result<String, DataError> {
    let (_, end) = single_statement(sql)?;
    let body: String = sql.chars().take(end).collect();
    Ok(format!("({body}\n)"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlClass {
    Read { materialisable: bool },
    Create { target: String },
    Refused { verb: String },
}

const READ_VERBS: [&str; 10] = [
    "SELECT",
    "WITH",
    "FROM",
    "PIVOT",
    "UNPIVOT",
    "VALUES",
    "SUMMARIZE",
    "DESCRIBE",
    "EXPLAIN",
    "SHOW",
];
const MATERIALISABLE: [&str; 6] = ["SELECT", "WITH", "FROM", "PIVOT", "UNPIVOT", "VALUES"];

/// DuckDB 1.5 parses a failed statement again with these spaces removed.
fn reparsed_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{a0}' | '\u{2000}'
            ..='\u{200b}' | '\u{202f}' | '\u{205f}' | '\u{2060}' | '\u{3000}' | '\u{feff}'
    )
}

pub fn classify_sql(sql: &str) -> Result<SqlClass, DataError> {
    if sql.chars().any(reparsed_space) {
        return Err(invalid("Replace non-ASCII spaces with plain spaces.")
            .with_hint("In a string, write chr(160) and similar instead."));
    }
    let (tokens, _) = single_statement(sql)?;
    if tokens
        .first()
        .is_none_or(|token| token.kind != TokenKind::Word)
    {
        return Err(invalid("The statement is empty."));
    }
    classify_tokens(&tokens)
}

fn text_at(tokens: &[Token], i: usize) -> Option<&str> {
    tokens.get(i).map(|token| token.text.as_str())
}

fn kind_at(tokens: &[Token], i: usize) -> Option<TokenKind> {
    tokens.get(i).map(|token| token.kind)
}

fn classify_tokens(tokens: &[Token]) -> Result<SqlClass, DataError> {
    let mut i = 0;
    let mut verb = tokens[0].text.clone();
    let with_clause = verb == "WITH";
    if with_clause {
        i = 1;
        if text_at(tokens, i) == Some("RECURSIVE") {
            i += 1;
        }
        loop {
            while i < tokens.len() && tokens[i].kind != TokenKind::Block {
                i += 1;
            }
            i += 1;
            if text_at(tokens, i) == Some("AS") {
                while i < tokens.len() && tokens[i].kind != TokenKind::Block {
                    i += 1;
                }
                i += 1;
            }
            if kind_at(tokens, i) == Some(TokenKind::Punct) {
                i += 1;
                continue;
            }
            break;
        }
        verb = match tokens.get(i) {
            Some(token) if token.kind == TokenKind::Word => token.text.clone(),
            _ => String::new(),
        };
        if verb.is_empty() {
            return Err(invalid("A WITH clause needs a statement after it."));
        }
        if verb == "WITH" {
            return Ok(SqlClass::Refused { verb });
        }
    }
    if verb == "EXPLAIN" {
        let skip = if text_at(tokens, i + 1) == Some("ANALYZE") {
            i + 2
        } else {
            i + 1
        };
        let operand = tokens.get(skip..).unwrap_or_default();
        if operand.is_empty() {
            return Ok(SqlClass::Refused { verb });
        }
        return Ok(match classify_tokens(operand)? {
            refused @ SqlClass::Refused { .. } => refused,
            SqlClass::Create { .. } => SqlClass::Refused {
                verb: "CREATE".into(),
            },
            SqlClass::Read { .. } => SqlClass::Read {
                materialisable: false,
            },
        });
    }
    if READ_VERBS.contains(&verb.as_str()) {
        return Ok(SqlClass::Read {
            materialisable: with_clause || MATERIALISABLE.contains(&verb.as_str()),
        });
    }
    if verb == "CREATE" {
        let mut j = i + 1;
        if text_at(tokens, j) == Some("OR") && text_at(tokens, j + 1) == Some("REPLACE") {
            j += 2;
        }
        if matches!(text_at(tokens, j), Some("TEMP" | "TEMPORARY")) {
            j += 1;
        }
        let object = text_at(tokens, j).map(str::to_owned);
        if !matches!(object.as_deref(), Some("TABLE" | "VIEW")) {
            return Ok(SqlClass::Refused {
                verb: format!("CREATE {}", object.unwrap_or_default())
                    .trim()
                    .to_owned(),
            });
        }
        let object = object.unwrap_or_default();
        j += 1;
        if text_at(tokens, j) == Some("IF")
            && text_at(tokens, j + 1) == Some("NOT")
            && text_at(tokens, j + 2) == Some("EXISTS")
        {
            j += 3;
        }
        let mut name_parts = Vec::new();
        while j < tokens.len() && tokens[j].kind != TokenKind::Block && tokens[j].text != "AS" {
            let raw = &tokens[j].raw;
            name_parts.push(raw.strip_suffix('.').unwrap_or(raw).to_owned());
            j += 1;
        }
        if kind_at(tokens, j) == Some(TokenKind::Block) {
            j += 1;
        }
        if text_at(tokens, j) != Some("AS") || name_parts.is_empty() {
            return Ok(SqlClass::Refused {
                verb: format!("CREATE {object}"),
            });
        }
        return Ok(SqlClass::Create {
            target: name_parts.join("."),
        });
    }
    Ok(SqlClass::Refused { verb })
}

/// `write_refused` for anything but a read (and, when allowed, a CREATE … AS).
pub fn gate_sql(sql: &str, allow_create: bool) -> Result<SqlClass, DataError> {
    let class = classify_sql(sql)?;
    match &class {
        SqlClass::Refused { verb } => Err(DataError::new("write_refused", &format!("{verb} is not allowed here."))
            .with_sql(sql)
            .with_hint(if allow_create {
                "Only SELECT-like statements and CREATE [OR REPLACE] TABLE|VIEW … AS … run here. Load data with data_load; export with data_export."
            } else {
                "Only SELECT-like statements run here."
            })),
        SqlClass::Create { .. } if !allow_create => Err(DataError::new("write_refused", "CREATE is not allowed here.")
            .with_sql(sql)
            .with_hint("Run CREATE TABLE … AS with data_sql, then show or export the table.")),
        _ => Ok(class),
    }
}

/// `tableIdentifierParts`: a table reference, not a SQL expression. Quoted parts keep their exact spaces and doubled quotes.
pub fn table_identifier_parts(input: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = input.chars().collect();
    let (mut start, mut stop) = (0, chars.len());
    while start < stop && js_space(chars[start]) {
        start += 1;
    }
    while stop > start && js_space(chars[stop - 1]) {
        stop -= 1;
    }
    let text = &chars[start..stop];
    let mut parts = Vec::new();
    let mut at = 0;
    while at < text.len() && parts.len() < 3 {
        while text.get(at).is_some_and(|c| js_space(*c)) {
            at += 1;
        }
        let mut part = String::new();
        if text.get(at) == Some(&'"') {
            at += 1;
            let mut closed = false;
            while at < text.len() {
                let ch = text[at];
                at += 1;
                if ch != '"' {
                    part.push(ch);
                } else if text.get(at) == Some(&'"') {
                    part.push('"');
                    at += 1;
                } else {
                    closed = true;
                    break;
                }
            }
            if !closed || part.is_empty() {
                return None;
            }
        } else {
            let first = *text.get(at)?;
            if !(first.is_alphabetic() || first == '_') {
                return None;
            }
            part.push(first);
            at += 1;
            while let Some(&ch) = text.get(at) {
                if ch.is_alphanumeric() || ch == '_' || ch == '$' || is_mark(ch) {
                    part.push(ch);
                    at += 1;
                } else {
                    break;
                }
            }
        }
        parts.push(part);
        while text.get(at).is_some_and(|c| js_space(*c)) {
            at += 1;
        }
        if at == text.len() {
            return Some(parts);
        }
        if text.get(at) != Some(&'.') {
            return None;
        }
        at += 1;
        if at == text.len() {
            return None;
        }
    }
    None
}

/// `\p{M}`: combining marks, the ranges an identifier can carry after its first letter.
fn is_mark(ch: char) -> bool {
    use unicode_normalization::char::is_combining_mark;
    is_combining_mark(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verb(sql: &str) -> SqlClass {
        classify_sql(sql).unwrap()
    }

    #[test]
    fn reads_creates_and_refusals_are_judged_like_pinned_node() {
        assert_eq!(
            verb("SELECT 1"),
            SqlClass::Read {
                materialisable: true
            }
        );
        assert_eq!(
            verb("with a as (select 1) select * from a"),
            SqlClass::Read {
                materialisable: true
            }
        );
        assert_eq!(
            verb("WITH a AS (SELECT 1) DELETE FROM t"),
            SqlClass::Refused {
                verb: "DELETE".into()
            }
        );
        assert_eq!(
            verb("SHOW TABLES"),
            SqlClass::Read {
                materialisable: false
            }
        );
        assert_eq!(
            verb("EXPLAIN ANALYZE DELETE FROM t"),
            SqlClass::Refused {
                verb: "DELETE".into()
            }
        );
        assert_eq!(
            verb("EXPLAIN CREATE TABLE x AS SELECT 1"),
            SqlClass::Refused {
                verb: "CREATE".into()
            }
        );
        assert_eq!(
            verb("create or replace table main.x as select 1"),
            SqlClass::Create {
                target: "main.x".into()
            }
        );
        assert_eq!(
            verb("CREATE TABLE x (a INT)"),
            SqlClass::Refused {
                verb: "CREATE TABLE".into()
            }
        );
        assert_eq!(
            verb("CREATE INDEX i ON t(a)"),
            SqlClass::Refused {
                verb: "CREATE INDEX".into()
            }
        );
        assert_eq!(
            verb("DELETE FROM sales"),
            SqlClass::Refused {
                verb: "DELETE".into()
            }
        );
        assert_eq!(
            verb("SELECT 'a;b' -- ;\n"),
            SqlClass::Read {
                materialisable: true
            }
        );
        assert_eq!(
            verb("SELECT $$;$$"),
            SqlClass::Read {
                materialisable: true
            }
        );
        assert_eq!(
            classify_sql("SELECT 1; DROP TABLE t").unwrap_err().message,
            "One statement per call."
        );
        assert_eq!(
            classify_sql("SELECT 1;  ").unwrap(),
            SqlClass::Read {
                materialisable: true
            }
        );
        assert_eq!(
            classify_sql("/* a /* b */ c */ DELETE FROM t").unwrap(),
            SqlClass::Refused {
                verb: "DELETE".into()
            }
        );
        assert_eq!(
            classify_sql("SELECT 'x'\n'; DROP TABLE t; '").unwrap(),
            SqlClass::Read {
                materialisable: true
            }
        );
        assert_eq!(
            classify_sql("SELECT\u{a0}1").unwrap_err().message,
            "Replace non-ASCII spaces with plain spaces."
        );
        assert_eq!(
            classify_sql("SELECT 1E'\\'' AS x, 'y'")
                .unwrap_err()
                .message,
            "Put a space before E'…' so the string reads one way."
        );
        assert_eq!(
            classify_sql("  ").unwrap_err().message,
            "The statement is empty."
        );
    }

    #[test]
    fn table_identifiers_accept_names_and_refuse_expressions() {
        assert_eq!(
            table_identifier_parts(" sales "),
            Some(vec!["sales".to_owned()])
        );
        assert_eq!(
            table_identifier_parts("main.\"Order Items\""),
            Some(vec!["main".to_owned(), "Order Items".to_owned()])
        );
        assert_eq!(table_identifier_parts("a.b.c.d"), None);
        assert_eq!(table_identifier_parts("SELECT 1"), None);
        assert_eq!(table_identifier_parts("a."), None);
    }

    #[test]
    fn a_query_relation_drops_the_terminator() {
        assert_eq!(query_relation("SELECT 1;").unwrap(), "(SELECT 1\n)");
    }
}
