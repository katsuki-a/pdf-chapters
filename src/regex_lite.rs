//! Linear-time $O(|w| \cdot |Q|)$ Thompson NFA regular expression engine.
//!
//! Guarantees polynomial time and bounded space on all patterns and inputs
//! (completely immune to catastrophic backtracking / ReDoS).
//!
//! Supported syntax:
//! - Literals and escapes: `\d`, `\D`, `\w`, `\W`, `\s`, `\S`, `\t`, `\n`, `\r`, `\.`, `\\`, etc.
//! - Wildcard: `.` (any character except `\n`)
//! - Anchors: `^` (start of string), `$` (end of string), `\b` (word boundary), `\B` (non-word boundary)
//! - Character classes: `[a-z0-9_]`, `[^...]` (with ranges and shorthand classes)
//! - Grouping & flags: `(...)`, `(?:...)`, `(?i)` (inline case-insensitive flag)
//! - Alternation: `a|b`
//! - Quantifiers: `*`, `+`, `?`, `{n}`, `{n,}`, `{n,m}` (bounded up to `MAX_REPEAT = 128`).

use crate::error::AppError;

/// Maximum bounded repetition count `{n,m}` to prevent NFA state explosion.
pub const MAX_REPEAT: usize = 128;
/// Maximum NFA states per compiled expression.
pub const MAX_NFA_STATES: usize = 4096;

#[derive(Debug, Clone)]
enum CharMatcher {
    Literal {
        ch: char,
        case_insensitive: bool,
    },
    AnyNotNewline,
    Digit(bool),
    Word(bool),
    Space(bool),
    Class {
        negated: bool,
        case_insensitive: bool,
        singles: Vec<char>,
        ranges: Vec<(char, char)>,
        shorthands: Vec<Shorthand>,
    },
}

#[derive(Debug, Clone, Copy)]
enum Shorthand {
    Digit(bool),
    Word(bool),
    Space(bool),
}

impl Shorthand {
    fn matches(self, c: char) -> bool {
        match self {
            Self::Digit(pos) => c.is_ascii_digit() == pos,
            Self::Word(pos) => is_word_char(c) == pos,
            Self::Space(pos) => c.is_whitespace() == pos,
        }
    }
}

impl CharMatcher {
    fn matches(&self, c: char) -> bool {
        match self {
            Self::Literal {
                ch,
                case_insensitive,
            } => chars_eq(*ch, c, *case_insensitive),
            Self::AnyNotNewline => c != '\n',
            Self::Digit(pos) => c.is_ascii_digit() == *pos,
            Self::Word(pos) => is_word_char(c) == *pos,
            Self::Space(pos) => c.is_whitespace() == *pos,
            Self::Class {
                negated,
                case_insensitive,
                singles,
                ranges,
                shorthands,
            } => {
                let mut hit = singles.iter().any(|&s| chars_eq(s, c, *case_insensitive))
                    || shorthands.iter().any(|sh| sh.matches(c));
                if !hit {
                    hit = ranges.iter().any(|&(lo, hi)| {
                        if *case_insensitive {
                            let cl = c.to_lowercase().next().unwrap_or(c);
                            let cu = c.to_uppercase().next().unwrap_or(c);
                            let lol = lo.to_lowercase().next().unwrap_or(lo);
                            let hil = hi.to_lowercase().next().unwrap_or(hi);
                            let lou = lo.to_uppercase().next().unwrap_or(lo);
                            let hiu = hi.to_uppercase().next().unwrap_or(hi);
                            (lol <= cl && cl <= hil) || (lou <= cu && cu <= hiu)
                        } else {
                            lo <= c && c <= hi
                        }
                    });
                }
                if *negated {
                    !hit
                } else {
                    hit
                }
            }
        }
    }
}

#[inline]
fn is_word_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

#[inline]
fn chars_eq(a: char, b: char, case_insensitive: bool) -> bool {
    if a == b {
        return true;
    }
    if !case_insensitive {
        return false;
    }
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(&b);
    }
    a.to_lowercase().eq(b.to_lowercase())
}

#[derive(Debug, Clone)]
enum Ast {
    Empty,
    AnchorStart,
    AnchorEnd,
    WordBoundary(bool),
    Match(CharMatcher),
    Seq(Vec<Ast>),
    Alt(Vec<Ast>),
    Repeat {
        node: Box<Ast>,
        min: usize,
        max: Option<usize>,
    },
}

#[derive(Debug, Clone)]
enum State {
    Consume { matcher: CharMatcher, out: usize },
    Split { out1: usize, out2: usize },
    AnchorStart { out: usize },
    AnchorEnd { out: usize },
    WordBoundary { positive: bool, out: usize },
    Accept,
}

/// Compiled linear-time Thompson NFA regular expression.
#[derive(Debug, Clone)]
pub struct Regex {
    pattern: String,
    states: Vec<State>,
    start: usize,
}

impl Regex {
    /// Compiles `pattern` into a Thompson NFA.
    pub fn compile(pattern: &str, case_insensitive: bool) -> Result<Self, AppError> {
        let mut parser = RegexParser::new(pattern, case_insensitive);
        let ast = parser.parse_alternation()?;
        if !parser.is_eof() {
            return Err(AppError::Usage(format!(
                "invalid regex '{pattern}': unexpected ')' at char {}",
                parser.pos
            )));
        }

        // Unanchored search is equivalent to `(?:[\s\S]*?)(?:<ast>)`, which in Thompson NFA
        // is simply injecting the start state at every character boundary during simulation!
        let mut builder = NfaBuilder::default();
        let accept = builder.push_state(State::Accept);
        let start = builder.compile_ast(&ast, accept)?;

        Ok(Self {
            pattern: pattern.to_string(),
            states: builder.states,
            start,
        })
    }

    /// Returns the original pattern string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    /// Returns `true` if `haystack` matches this regular expression anywhere (unanchored unless `^`/`$` used).
    ///
    /// Time complexity: $O(|haystack| \cdot |states|)$ worst-case guaranteed.
    #[must_use]
    pub fn is_match(&self, haystack: &str) -> bool {
        let chars: Vec<char> = haystack.chars().collect();
        let n_states = self.states.len();
        let mut current = Vec::with_capacity(n_states);
        let mut next = Vec::with_capacity(n_states);
        let mut visited = vec![false; n_states];

        for idx in 0..=chars.len() {
            let prev_ch = idx.checked_sub(1).and_then(|i| chars.get(i).copied());
            let next_ch = chars.get(idx).copied();

            // Unanchored start injection at every position `idx`.
            visited.fill(false);
            for &s in &current {
                visited[s] = true;
            }
            // Re-evaluate zero-width assertions (e.g., `$` or `\b`) on existing active states
            // and inject `self.start` for unanchored matching.
            let existing = std::mem::take(&mut current);
            visited.fill(false);
            for s in existing {
                self.add_epsilon_closure(
                    s,
                    idx,
                    chars.len(),
                    prev_ch,
                    next_ch,
                    &mut visited,
                    &mut current,
                );
            }
            self.add_epsilon_closure(
                self.start,
                idx,
                chars.len(),
                prev_ch,
                next_ch,
                &mut visited,
                &mut current,
            );

            if current
                .iter()
                .any(|&s| matches!(self.states[s], State::Accept))
            {
                return true;
            }

            let Some(ch) = next_ch else {
                break;
            };

            next.clear();
            let mut next_seen = vec![false; n_states];
            for &s in &current {
                if let State::Consume { matcher, out } = &self.states[s] {
                    if matcher.matches(ch) && !next_seen[*out] {
                        next_seen[*out] = true;
                        next.push(*out);
                    }
                }
            }
            std::mem::swap(&mut current, &mut next);
        }

        false
    }

    #[allow(clippy::too_many_arguments)]
    fn add_epsilon_closure(
        &self,
        state_idx: usize,
        pos: usize,
        total_len: usize,
        prev_ch: Option<char>,
        next_ch: Option<char>,
        visited: &mut [bool],
        out_list: &mut Vec<usize>,
    ) {
        let mut stack = vec![state_idx];
        while let Some(s) = stack.pop() {
            if visited[s] {
                continue;
            }
            visited[s] = true;

            match &self.states[s] {
                State::Split { out1, out2 } => {
                    stack.push(*out2);
                    stack.push(*out1);
                }
                State::AnchorStart { out } => {
                    if pos == 0 {
                        stack.push(*out);
                    }
                }
                State::AnchorEnd { out } => {
                    if pos == total_len {
                        stack.push(*out);
                    }
                }
                State::WordBoundary { positive, out } => {
                    let prev_w = prev_ch.is_some_and(is_word_char);
                    let next_w = next_ch.is_some_and(is_word_char);
                    let is_boundary = prev_w != next_w;
                    if is_boundary == *positive {
                        stack.push(*out);
                    }
                }
                State::Consume { .. } | State::Accept => {
                    out_list.push(s);
                }
            }
        }
    }
}

#[derive(Default)]
struct NfaBuilder {
    states: Vec<State>,
}

impl NfaBuilder {
    fn push_state(&mut self, state: State) -> usize {
        let id = self.states.len();
        self.states.push(state);
        id
    }

    fn compile_ast(&mut self, ast: &Ast, next: usize) -> Result<usize, AppError> {
        if self.states.len() > MAX_NFA_STATES {
            return Err(AppError::Usage(
                "regular expression is too large (exceeds maximum NFA state limit)".to_string(),
            ));
        }

        match ast {
            Ast::Empty => Ok(next),
            Ast::AnchorStart => Ok(self.push_state(State::AnchorStart { out: next })),
            Ast::AnchorEnd => Ok(self.push_state(State::AnchorEnd { out: next })),
            Ast::WordBoundary(positive) => Ok(self.push_state(State::WordBoundary {
                positive: *positive,
                out: next,
            })),
            Ast::Match(matcher) => Ok(self.push_state(State::Consume {
                matcher: matcher.clone(),
                out: next,
            })),
            Ast::Seq(items) => {
                let mut cur = next;
                for item in items.iter().rev() {
                    cur = self.compile_ast(item, cur)?;
                }
                Ok(cur)
            }
            Ast::Alt(branches) => {
                let Some((last, rest)) = branches.split_last() else {
                    return Ok(next);
                };
                let mut cur = self.compile_ast(last, next)?;
                for branch in rest.iter().rev() {
                    let b_entry = self.compile_ast(branch, next)?;
                    cur = self.push_state(State::Split {
                        out1: b_entry,
                        out2: cur,
                    });
                }
                Ok(cur)
            }
            Ast::Repeat { node, min, max } => {
                let tail = match max {
                    None => {
                        // Zero-or-more Kleene star tail: `split(body -> split_id, next)`
                        let split_id = self.push_state(State::Split {
                            out1: next,
                            out2: next,
                        });
                        let body = self.compile_ast(node, split_id)?;
                        self.states[split_id] = State::Split {
                            out1: body,
                            out2: next,
                        };
                        split_id
                    }
                    Some(max_val) => {
                        let optional_copies = max_val.saturating_sub(*min);
                        let mut cur = next;
                        for _ in 0..optional_copies {
                            let body = self.compile_ast(node, cur)?;
                            cur = self.push_state(State::Split {
                                out1: body,
                                out2: cur,
                            });
                        }
                        cur
                    }
                };

                let mut cur = tail;
                for _ in 0..*min {
                    cur = self.compile_ast(node, cur)?;
                }
                Ok(cur)
            }
        }
    }
}

struct RegexParser {
    pattern: String,
    chars: Vec<char>,
    pos: usize,
    case_insensitive: bool,
}

impl RegexParser {
    fn new(pattern: &str, case_insensitive: bool) -> Self {
        Self {
            pattern: pattern.to_string(),
            chars: pattern.chars().collect(),
            pos: 0,
            case_insensitive,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn err(&self, msg: &str) -> AppError {
        AppError::Usage(format!("invalid regex '{}': {msg}", self.pattern))
    }

    fn parse_alternation(&mut self) -> Result<Ast, AppError> {
        let mut branches = vec![self.parse_sequence()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_sequence()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap_or(Ast::Empty))
        } else {
            Ok(Ast::Alt(branches))
        }
    }

    fn parse_sequence(&mut self) -> Result<Ast, AppError> {
        let mut seq = Vec::new();
        while let Some(c) = self.peek() {
            if c == ')' || c == '|' {
                break;
            }
            // Handle inline modifier `(?i)` at sequence level.
            if c == '('
                && self.chars.get(self.pos + 1) == Some(&'?')
                && self.chars.get(self.pos + 2) == Some(&'i')
                && self.chars.get(self.pos + 3) == Some(&')')
            {
                self.pos += 4;
                self.case_insensitive = true;
                continue;
            }
            let atom = self.parse_atom()?;
            let quantified = self.parse_quantifier(atom)?;
            seq.push(quantified);
        }
        match seq.len() {
            0 => Ok(Ast::Empty),
            1 => Ok(seq.pop().unwrap_or(Ast::Empty)),
            _ => Ok(Ast::Seq(seq)),
        }
    }

    fn parse_atom(&mut self) -> Result<Ast, AppError> {
        let ch = self
            .next_char()
            .ok_or_else(|| self.err("unexpected end of pattern"))?;

        match ch {
            '^' => Ok(Ast::AnchorStart),
            '$' => Ok(Ast::AnchorEnd),
            '.' => Ok(Ast::Match(CharMatcher::AnyNotNewline)),
            '*' | '+' | '?' | '{' => Err(self.err("quantifier has nothing to repeat")),
            '(' => {
                let saved_ci = self.case_insensitive;
                if self.peek() == Some('?') {
                    self.pos += 1;
                    match self.peek() {
                        Some(':') => {
                            self.pos += 1;
                        }
                        Some('i') => {
                            self.pos += 1;
                            self.case_insensitive = true;
                            if self.peek() == Some(':') {
                                self.pos += 1;
                            }
                        }
                        _ => return Err(self.err("unsupported '(?...' group modifier")),
                    }
                }
                let inner = self.parse_alternation()?;
                if self.next_char() != Some(')') {
                    return Err(self.err("unclosed '(' group"));
                }
                self.case_insensitive = saved_ci;
                Ok(inner)
            }
            '[' => self.parse_char_class(),
            '\\' => self.parse_escape(),
            lit => Ok(Ast::Match(CharMatcher::Literal {
                ch: lit,
                case_insensitive: self.case_insensitive,
            })),
        }
    }

    fn parse_escape(&mut self) -> Result<Ast, AppError> {
        let esc = self
            .next_char()
            .ok_or_else(|| self.err("trailing '\\' at end of pattern"))?;
        match esc {
            'd' => Ok(Ast::Match(CharMatcher::Digit(true))),
            'D' => Ok(Ast::Match(CharMatcher::Digit(false))),
            'w' => Ok(Ast::Match(CharMatcher::Word(true))),
            'W' => Ok(Ast::Match(CharMatcher::Word(false))),
            's' => Ok(Ast::Match(CharMatcher::Space(true))),
            'S' => Ok(Ast::Match(CharMatcher::Space(false))),
            'b' => Ok(Ast::WordBoundary(true)),
            'B' => Ok(Ast::WordBoundary(false)),
            'n' => Ok(Ast::Match(CharMatcher::Literal {
                ch: '\n',
                case_insensitive: false,
            })),
            'r' => Ok(Ast::Match(CharMatcher::Literal {
                ch: '\r',
                case_insensitive: false,
            })),
            't' => Ok(Ast::Match(CharMatcher::Literal {
                ch: '\t',
                case_insensitive: false,
            })),
            other => Ok(Ast::Match(CharMatcher::Literal {
                ch: other,
                case_insensitive: self.case_insensitive,
            })),
        }
    }

    fn parse_char_class(&mut self) -> Result<Ast, AppError> {
        let mut negated = false;
        if self.peek() == Some('^') {
            negated = true;
            self.pos += 1;
        }

        let mut singles = Vec::new();
        let mut ranges = Vec::new();
        let mut shorthands = Vec::new();
        let mut first = true;

        loop {
            let Some(c) = self.next_char() else {
                return Err(self.err("unclosed '[' character class"));
            };
            if c == ']' && !first {
                break;
            }
            first = false;

            let start_char = if c == '\\' {
                let esc = self
                    .next_char()
                    .ok_or_else(|| self.err("unterminated escape in '[' class"))?;
                match esc {
                    'd' => {
                        shorthands.push(Shorthand::Digit(true));
                        continue;
                    }
                    'D' => {
                        shorthands.push(Shorthand::Digit(false));
                        continue;
                    }
                    'w' => {
                        shorthands.push(Shorthand::Word(true));
                        continue;
                    }
                    'W' => {
                        shorthands.push(Shorthand::Word(false));
                        continue;
                    }
                    's' => {
                        shorthands.push(Shorthand::Space(true));
                        continue;
                    }
                    'S' => {
                        shorthands.push(Shorthand::Space(false));
                        continue;
                    }
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    other => other,
                }
            } else {
                c
            };

            if self.peek() == Some('-') && self.chars.get(self.pos + 1) != Some(&']') {
                self.pos += 1; // consume '-'
                let end_raw = self
                    .next_char()
                    .ok_or_else(|| self.err("unclosed range in '[' class"))?;
                let end_char = if end_raw == '\\' {
                    self.next_char()
                        .ok_or_else(|| self.err("unterminated escape in range"))?
                } else {
                    end_raw
                };
                if start_char > end_char {
                    return Err(self.err("character class range out of order (start > end)"));
                }
                ranges.push((start_char, end_char));
            } else {
                singles.push(start_char);
            }
        }

        Ok(Ast::Match(CharMatcher::Class {
            negated,
            case_insensitive: self.case_insensitive,
            singles,
            ranges,
            shorthands,
        }))
    }

    fn parse_quantifier(&mut self, node: Ast) -> Result<Ast, AppError> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => {
                self.pos += 1;
                let min_val = self.read_decimal()?;
                let max_val = if self.peek() == Some(',') {
                    self.pos += 1;
                    if self.peek() == Some('}') {
                        None
                    } else {
                        Some(self.read_decimal()?)
                    }
                } else {
                    Some(min_val)
                };
                if self.next_char() != Some('}') {
                    return Err(self.err("unclosed '{m,n}' repetition quantifier"));
                }
                if min_val > MAX_REPEAT || max_val.is_some_and(|m| m > MAX_REPEAT) {
                    return Err(self.err(&format!(
                        "repetition bound exceeds maximum supported limit ({MAX_REPEAT})"
                    )));
                }
                if let Some(m) = max_val {
                    if m < min_val {
                        return Err(self.err("invalid '{min,max}' quantifier with max < min"));
                    }
                }
                (min_val, max_val)
            }
            _ => return Ok(node),
        };

        // Optional lazy modifier `*?`, `+?`, `??` — for boolean `is_match`, match existence
        // is mathematically identical to greedy quantification!
        if self.peek() == Some('?') {
            self.pos += 1;
        }

        if matches!(
            node,
            Ast::AnchorStart | Ast::AnchorEnd | Ast::WordBoundary(_)
        ) {
            return Err(self.err("cannot apply quantifier to zero-width anchor"));
        }

        Ok(Ast::Repeat {
            node: Box::new(node),
            min,
            max,
        })
    }

    fn read_decimal(&mut self) -> Result<usize, AppError> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(self.err("expected integer inside '{...}' quantifier"));
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<usize>()
            .map_err(|_| self.err("quantifier integer overflow"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_and_front_matter_patterns() {
        let re = Regex::compile(r"^(Preface|Foreword|Index|Colophon)$", true).unwrap();
        assert!(re.is_match("preface"));
        assert!(re.is_match("INDEX"));
        assert!(!re.is_match("Chapter 1: Preface to Architecture"));

        let ch = Regex::compile(r"^Chapter\s+\d+\b", false).unwrap();
        assert!(ch.is_match("Chapter 1: Introduction"));
        assert!(ch.is_match("Chapter 12"));
        assert!(!ch.is_match("chapter 1"));
    }

    #[test]
    fn redos_immune_on_pathological_pattern() {
        // Classic ReDoS pattern `(a+)+$` on `"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaab"` finishes instantly!
        let re = Regex::compile(r"^(a+)+$", false).unwrap();
        let evil = format!("{}b", "a".repeat(200));
        assert!(!re.is_match(&evil));
    }
}
