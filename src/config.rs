//! Configuration file loader (`--config`) supporting `.toml`, `.json`, and `.yaml`/`.yml`.
//!
//! Precedence contract: `CLI flags > Config file > Built-in defaults`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::error::AppError;
use crate::matter::MatterPolicy;
use crate::splitter::SamePagePolicy;

/// Declarative split preferences loaded from a TOML, JSON, or YAML configuration file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileConfig {
    pub output_dir: Option<String>,
    pub max_depth: Option<usize>,
    pub all_depths: Option<bool>,
    pub same_page: Option<SamePagePolicy>,
    pub include_unindexed: Option<bool>,
    pub front_matter: Option<MatterPolicy>,
    pub back_matter: Option<MatterPolicy>,
    pub include: Option<String>,
    pub exclude: Option<String>,
    pub ignore_case: Option<bool>,
    pub min_pages: Option<usize>,
    pub start_index: Option<usize>,
    pub prefix_width: Option<usize>,
    pub no_clobber: Option<bool>,
    pub preserve_metadata: Option<bool>,
    pub format: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Scalar {
    Bool(bool),
    Int(i64),
    Str(String),
}

impl FileConfig {
    /// Reads and validates a `.toml`, `.json`, or `.yaml`/`.yml` configuration file.
    pub fn load(path: &Path) -> Result<Self, AppError> {
        let path_str = path.display().to_string();
        let content = fs::read_to_string(path).map_err(|e| {
            AppError::Usage(format!("failed to read config file '{path_str}': {e}"))
        })?;

        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let map = match ext.as_str() {
            "json" => parse_flat_json(&content, &path_str)?,
            "yaml" | "yml" => parse_flat_yaml(&content, &path_str)?,
            "toml" => parse_flat_toml(&content, &path_str)?,
            _ => {
                let trimmed = content.trim_start();
                if trimmed.starts_with('{') {
                    parse_flat_json(&content, &path_str)?
                } else if content.contains(" = ") {
                    parse_flat_toml(&content, &path_str)?
                } else {
                    parse_flat_yaml(&content, &path_str)?
                }
            }
        };

        Self::from_map(&map, &path_str)
    }

    fn from_map(map: &BTreeMap<String, Scalar>, source: &str) -> Result<Self, AppError> {
        let mut cfg = Self::default();
        for (raw_key, val) in map {
            let norm = raw_key.replace('-', "_");
            match norm.as_str() {
                "output" | "output_dir" => cfg.output_dir = Some(expect_str(source, raw_key, val)?),
                "max_depth" => cfg.max_depth = Some(expect_pos_usize(source, raw_key, val, 1)?),
                "all_depths" => cfg.all_depths = Some(expect_bool(source, raw_key, val)?),
                "same_page" => {
                    let s = expect_str(source, raw_key, val)?;
                    cfg.same_page = Some(SamePagePolicy::parse(&s).ok_or_else(|| {
                        AppError::Usage(format!(
                            "config '{source}': invalid 'same_page' value '{s}' (expected 'shallowest' or 'deepest')"
                        ))
                    })?);
                }
                "include_unindexed" => {
                    cfg.include_unindexed = Some(expect_bool(source, raw_key, val)?);
                }
                "front_matter" => {
                    let s = expect_str(source, raw_key, val)?;
                    cfg.front_matter = Some(MatterPolicy::parse(&s).ok_or_else(|| {
                        AppError::Usage(format!(
                            "config '{source}': invalid 'front_matter' value '{s}' (expected 'keep' or 'skip')"
                        ))
                    })?);
                }
                "back_matter" => {
                    let s = expect_str(source, raw_key, val)?;
                    cfg.back_matter = Some(MatterPolicy::parse(&s).ok_or_else(|| {
                        AppError::Usage(format!(
                            "config '{source}': invalid 'back_matter' value '{s}' (expected 'keep' or 'skip')"
                        ))
                    })?);
                }
                "include" | "include_regex" => {
                    let s = expect_str(source, raw_key, val)?;
                    if !s.is_empty() {
                        cfg.include = Some(s);
                    }
                }
                "exclude" | "exclude_regex" => {
                    let s = expect_str(source, raw_key, val)?;
                    if !s.is_empty() {
                        cfg.exclude = Some(s);
                    }
                }
                "ignore_case" => cfg.ignore_case = Some(expect_bool(source, raw_key, val)?),
                "min_pages" => cfg.min_pages = Some(expect_pos_usize(source, raw_key, val, 1)?),
                "start_index" => cfg.start_index = Some(expect_pos_usize(source, raw_key, val, 0)?),
                "prefix_width" => {
                    cfg.prefix_width = Some(expect_pos_usize(source, raw_key, val, 1)?);
                }
                "no_clobber" => cfg.no_clobber = Some(expect_bool(source, raw_key, val)?),
                "preserve_metadata" => {
                    cfg.preserve_metadata = Some(expect_bool(source, raw_key, val)?);
                }
                "format" => cfg.format = Some(expect_str(source, raw_key, val)?),
                unknown => {
                    return Err(AppError::Usage(format!(
                        "config '{source}': unknown configuration key '{unknown}'"
                    )));
                }
            }
        }
        Ok(cfg)
    }
}

fn expect_str(source: &str, key: &str, val: &Scalar) -> Result<String, AppError> {
    match val {
        Scalar::Str(s) => Ok(s.clone()),
        _ => Err(AppError::Usage(format!(
            "config '{source}': key '{key}' expects a string value"
        ))),
    }
}

fn expect_bool(source: &str, key: &str, val: &Scalar) -> Result<bool, AppError> {
    match val {
        Scalar::Bool(b) => Ok(*b),
        _ => Err(AppError::Usage(format!(
            "config '{source}': key '{key}' expects a boolean (true/false)"
        ))),
    }
}

fn expect_pos_usize(
    source: &str,
    key: &str,
    val: &Scalar,
    min_val: usize,
) -> Result<usize, AppError> {
    match val {
        Scalar::Int(n) => {
            let u = usize::try_from(*n).map_err(|_| {
                AppError::Usage(format!(
                    "config '{source}': key '{key}' must be >= {min_val} (got {n})"
                ))
            })?;
            if u < min_val {
                return Err(AppError::Usage(format!(
                    "config '{source}': key '{key}' must be >= {min_val} (got {u})"
                )));
            }
            Ok(u)
        }
        _ => Err(AppError::Usage(format!(
            "config '{source}': key '{key}' expects an integer"
        ))),
    }
}

/// Accepted optional section names (`pdf-splitter`/`pdf_splitter` kept for
/// backward compatibility with configs written before the rename).
fn is_section_name(name: &str) -> bool {
    matches!(
        name,
        "split" | "defaults" | "pdf-chapters" | "pdf_chapters" | "pdf-splitter" | "pdf_splitter"
    )
}

fn parse_flat_toml(content: &str, source: &str) -> Result<BTreeMap<String, Scalar>, AppError> {
    let mut out = BTreeMap::new();
    for (line_idx, raw_line) in content.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            if !is_section_name(sec) {
                return Err(AppError::Usage(format!(
                    "config '{source}' line {}: unknown TOML section '[{sec}]'",
                    line_idx + 1
                )));
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(AppError::Usage(format!(
                "config '{source}' line {}: expected 'key = value'",
                line_idx + 1
            )));
        };
        let key = unquote_key(k.trim());
        let val = parse_scalar_token(v.trim(), source, line_idx + 1)?;
        out.insert(key, val);
    }
    Ok(out)
}

fn parse_flat_yaml(content: &str, source: &str) -> Result<BTreeMap<String, Scalar>, AppError> {
    let mut out = BTreeMap::new();
    for (line_idx, raw_line) in content.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() || line == "---" || line == "..." {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(AppError::Usage(format!(
                "config '{source}' line {}: expected 'key: value'",
                line_idx + 1
            )));
        };
        let key = unquote_key(k.trim());
        let val_str = v.trim();
        if val_str.is_empty() {
            // Optional top-level section header such as `split:`
            if is_section_name(&key) {
                continue;
            }
            return Err(AppError::Usage(format!(
                "config '{source}' line {}: missing value for key '{key}'",
                line_idx + 1
            )));
        }
        let val = parse_yaml_scalar(val_str, source, line_idx + 1)?;
        out.insert(key, val);
    }
    Ok(out)
}

fn parse_flat_json(content: &str, source: &str) -> Result<BTreeMap<String, Scalar>, AppError> {
    let chars: Vec<char> = content.chars().collect();
    let mut pos = 0usize;
    skip_json_ws(&chars, &mut pos);
    if chars.get(pos) != Some(&'{') {
        return Err(AppError::Usage(format!(
            "config '{source}': JSON root must be an object '{{ ... }}'"
        )));
    }
    pos += 1;
    let mut out = BTreeMap::new();

    loop {
        skip_json_ws(&chars, &mut pos);
        if chars.get(pos) == Some(&'}') {
            pos += 1;
            break;
        }
        let key = read_json_string(&chars, &mut pos, source)?;
        skip_json_ws(&chars, &mut pos);
        if chars.get(pos) != Some(&':') {
            return Err(AppError::Usage(format!(
                "config '{source}': expected ':' after key '{key}'"
            )));
        }
        pos += 1;
        skip_json_ws(&chars, &mut pos);

        match chars.get(pos).copied() {
            Some('"') => {
                let s = read_json_string(&chars, &mut pos, source)?;
                out.insert(key, Scalar::Str(s));
            }
            Some('t') if chars[pos..].starts_with(&['t', 'r', 'u', 'e']) => {
                pos += 4;
                out.insert(key, Scalar::Bool(true));
            }
            Some('f') if chars[pos..].starts_with(&['f', 'a', 'l', 's', 'e']) => {
                pos += 5;
                out.insert(key, Scalar::Bool(false));
            }
            Some('n') if chars[pos..].starts_with(&['n', 'u', 'l', 'l']) => {
                pos += 4;
            }
            Some(c) if c == '-' || c.is_ascii_digit() => {
                let start = pos;
                pos += 1;
                while chars.get(pos).is_some_and(char::is_ascii_digit) {
                    pos += 1;
                }
                let num_s: String = chars[start..pos].iter().collect();
                let n = num_s.parse::<i64>().map_err(|_| {
                    AppError::Usage(format!("config '{source}': invalid integer '{num_s}'"))
                })?;
                out.insert(key, Scalar::Int(n));
            }
            _ => {
                return Err(AppError::Usage(format!(
                    "config '{source}': unsupported JSON value for key '{key}'"
                )));
            }
        }

        skip_json_ws(&chars, &mut pos);
        match chars.get(pos) {
            Some(',') => {
                pos += 1;
            }
            Some('}') => {
                pos += 1;
                break;
            }
            _ => {
                return Err(AppError::Usage(format!(
                    "config '{source}': expected ',' or '}}' in JSON object"
                )));
            }
        }
    }

    skip_json_ws(&chars, &mut pos);
    if pos != chars.len() {
        return Err(AppError::Usage(format!(
            "config '{source}': unexpected trailing content after JSON object"
        )));
    }
    Ok(out)
}

fn skip_json_ws(chars: &[char], pos: &mut usize) {
    while chars.get(*pos).is_some_and(|c| c.is_ascii_whitespace()) {
        *pos += 1;
    }
}

fn read_json_string(chars: &[char], pos: &mut usize, source: &str) -> Result<String, AppError> {
    if chars.get(*pos) != Some(&'"') {
        return Err(AppError::Usage(format!(
            "config '{source}': expected '\"' string at char {pos}"
        )));
    }
    *pos += 1;
    let mut out = String::new();
    while let Some(&c) = chars.get(*pos) {
        *pos += 1;
        match c {
            '"' => return Ok(out),
            '\\' => {
                let Some(&esc) = chars.get(*pos) else {
                    break;
                };
                *pos += 1;
                match esc {
                    '"' | '\\' | '/' => out.push(esc),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            other => out.push(other),
        }
    }
    Err(AppError::Usage(format!(
        "config '{source}': unterminated string literal"
    )))
}

fn strip_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_backslash = false;

    for (byte_idx, ch) in line.char_indices() {
        if in_double {
            if ch == '"' && !prev_backslash {
                in_double = false;
            }
            prev_backslash = ch == '\\' && !prev_backslash;
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..byte_idx],
                _ => {}
            }
        }
    }
    line
}

fn unquote_key(k: &str) -> String {
    k.trim_matches(['"', '\'']).to_string()
}

fn parse_scalar_token(raw: &str, source: &str, line_no: usize) -> Result<Scalar, AppError> {
    if raw == "true" {
        return Ok(Scalar::Bool(true));
    }
    if raw == "false" {
        return Ok(Scalar::Bool(false));
    }
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        // Single-quoted literal string (TOML/YAML raw regex friendly!)
        return Ok(Scalar::Str(inner.to_string()));
    }
    if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        let chars: Vec<char> = raw.chars().collect();
        let mut p = 0;
        let s = read_json_string(&chars, &mut p, source)?;
        return Ok(Scalar::Str(s));
    }
    if let Ok(n) = raw.parse::<i64>() {
        return Ok(Scalar::Int(n));
    }
    Err(AppError::Usage(format!(
        "config '{source}' line {line_no}: invalid value '{raw}'"
    )))
}

fn parse_yaml_scalar(raw: &str, source: &str, line_no: usize) -> Result<Scalar, AppError> {
    if matches!(raw, "null" | "~") {
        return Ok(Scalar::Str(String::new()));
    }
    if let Ok(sc) = parse_scalar_token(raw, source, line_no) {
        return Ok(sc);
    }
    // Unquoted YAML string
    Ok(Scalar::Str(raw.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toml_yaml_and_json_equivalently() {
        let toml_map = parse_flat_toml(
            r#"
            [split]
            max_depth = 2
            same_page = "deepest"
            front_matter = "skip"
            back_matter = "skip"
            exclude = '^(Appendix|Glossary)'
            min_pages = 2
            "#,
            "test.toml",
        )
        .unwrap();
        let cfg_toml = FileConfig::from_map(&toml_map, "test.toml").unwrap();

        let yaml_map = parse_flat_yaml(
            r#"
            ---
            max_depth: 2
            same_page: deepest
            front_matter: skip
            back_matter: skip
            exclude: '^(Appendix|Glossary)'
            min_pages: 2
            "#,
            "test.yaml",
        )
        .unwrap();
        let cfg_yaml = FileConfig::from_map(&yaml_map, "test.yaml").unwrap();

        let json_map = parse_flat_json(
            r#"{
                "max_depth": 2,
                "same_page": "deepest",
                "front_matter": "skip",
                "back_matter": "skip",
                "exclude": "^(Appendix|Glossary)",
                "min_pages": 2
            }"#,
            "test.json",
        )
        .unwrap();
        let cfg_json = FileConfig::from_map(&json_map, "test.json").unwrap();

        assert_eq!(cfg_toml, cfg_yaml);
        assert_eq!(cfg_yaml, cfg_json);
        assert_eq!(cfg_toml.max_depth, Some(2));
        assert_eq!(cfg_toml.same_page, Some(SamePagePolicy::Deepest));
        assert_eq!(cfg_toml.front_matter, Some(MatterPolicy::Skip));
    }
}
