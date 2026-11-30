/// Splits a shell command line into segments of tokens.
///
/// Segments end at an unquoted `&&`, `||`, `;`, `|`, `&` or newline. Text inside
/// `$(...)` and backticks is kept whole. Empty segments are dropped.
pub fn split_segments(command: &str) -> Vec<Vec<String>> {
    split_raw(command)
        .iter()
        .map(|segment| tokenize(segment))
        .filter(|tokens| !tokens.is_empty())
        .collect()
}

fn tokenize(segment: &str) -> Vec<String> {
    shell_words::split(segment)
        .unwrap_or_else(|_| segment.split_whitespace().map(String::from).collect())
}

fn split_raw(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut splitter = Splitter {
        chars: &chars,
        i: 0,
        quote: Quote::None,
        backtick: false,
        parens: 0,
        heredocs: Vec::new(),
        current: String::new(),
        segments: Vec::new(),
    };
    while let Some(c) = splitter.peek(0) {
        splitter.step(c);
    }
    splitter.segments.push(splitter.current);
    splitter.segments
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    None,
    Single,
    Double,
}

struct Splitter<'a> {
    chars: &'a [char],
    i: usize,
    quote: Quote,
    backtick: bool,
    /// Depth of open `$(`.
    parens: usize,
    /// Delimiter and `<<-` flag of each heredoc whose body starts after the next newline.
    heredocs: Vec<(String, bool)>,
    current: String,
    segments: Vec<String>,
}

impl Splitter<'_> {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.i + ahead).copied()
    }

    /// Copies the next `n` chars into the current segment.
    fn keep(&mut self, n: usize) {
        let end = (self.i + n).min(self.chars.len());
        self.current
            .extend(self.chars.get(self.i..end).unwrap_or_default());
        self.i = end;
    }

    fn step(&mut self, c: char) {
        match self.quote {
            Quote::None | Quote::Double if c == '\\' => return self.keep(2),
            Quote::None => return self.step_unquoted(c),
            Quote::Single if c == '\'' => self.quote = Quote::None,
            Quote::Double if c == '"' => self.quote = Quote::None,
            Quote::Single | Quote::Double => {}
        }
        self.keep(1);
    }

    fn step_unquoted(&mut self, c: char) {
        let next = self.peek(1);
        let top_level = !self.backtick && self.parens == 0;
        match (c, next) {
            ('\'', _) => self.quote = Quote::Single,
            ('"', _) => self.quote = Quote::Double,
            ('`', _) => self.backtick = !self.backtick,
            ('$', Some('(')) => {
                self.parens += 1;
                return self.keep(2);
            }
            (')', _) if self.parens > 0 => self.parens -= 1,
            ('<', Some('<')) if top_level => return self.take_heredoc(),
            _ => {
                if top_level && self.take_operator(c, next) {
                    return;
                }
            }
        }
        self.keep(1);
    }

    /// At `<<`: keeps a here-string `<<<` as text, or notes the delimiter of a heredoc.
    fn take_heredoc(&mut self) {
        if self.peek(2) == Some('<') {
            return self.keep(3);
        }
        self.keep(2);
        let rest = self.chars.get(self.i..).unwrap_or_default();
        if let Some(heredoc) = heredoc_delimiter(rest) {
            self.heredocs.push(heredoc);
        }
    }

    /// Ends the segment when `c` starts an operator; a newline also skips the pending
    /// heredoc bodies. Returns false when `c` is text.
    fn take_operator(&mut self, c: char, next: Option<char>) -> bool {
        let redirect = c == '&'
            && (matches!(self.current.chars().last(), Some('>' | '<')) || next == Some('>'));
        let Some(width) = operator_width(c, next).filter(|_| !redirect) else {
            return false;
        };
        self.segments.push(std::mem::take(&mut self.current));
        self.i += width;
        if c == '\n' {
            for (word, strip_tabs) in self.heredocs.drain(..) {
                self.i = skip_heredoc_body(self.chars, self.i, &word, strip_tabs);
            }
        }
        true
    }
}

/// Reads the delimiter after `<<`: `[-] WORD`, where WORD may be quoted.
fn heredoc_delimiter(rest: &[char]) -> Option<(String, bool)> {
    let strip_tabs = rest.first() == Some(&'-');
    let rest = &rest[usize::from(strip_tabs)..];
    let rest = &rest[rest.iter().take_while(|c| matches!(c, ' ' | '\t')).count()..];
    let word: String = match rest.first()? {
        &quote @ ('\'' | '"') => rest[1..].iter().take_while(|&&c| c != quote).collect(),
        _ => rest
            .iter()
            .take_while(|c| {
                !c.is_whitespace() && !matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')')
            })
            .collect(),
    };
    (!word.is_empty()).then_some((word, strip_tabs))
}

/// Returns the index after the line that equals `word` (or the end of input).
fn skip_heredoc_body(chars: &[char], mut i: usize, word: &str, strip_tabs: bool) -> usize {
    while i < chars.len() {
        let end = chars[i..]
            .iter()
            .position(|&c| c == '\n')
            .map_or(chars.len(), |n| i + n);
        let line: String = chars[i..end].iter().collect();
        i = (end + 1).min(chars.len());
        let line = if strip_tabs {
            line.trim_start_matches('\t')
        } else {
            &line
        };
        if line == word {
            break;
        }
    }
    i
}

fn operator_width(c: char, next: Option<char>) -> Option<usize> {
    match (c, next) {
        ('&', Some('&')) | ('|', Some('|')) => Some(2),
        ('&' | '|' | ';' | '\n', _) => Some(1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(|t| (*t).to_owned()).collect()
    }

    #[test]
    fn splits_on_every_unquoted_operator() {
        let cases: &[(&str, &str, Vec<Vec<String>>)] = &[
            ("and", "a && b", vec![v(&["a"]), v(&["b"])]),
            ("or", "a || b", vec![v(&["a"]), v(&["b"])]),
            ("semicolon", "a; b", vec![v(&["a"]), v(&["b"])]),
            ("pipe", "a | b", vec![v(&["a"]), v(&["b"])]),
            ("background", "a & b", vec![v(&["a"]), v(&["b"])]),
            ("newline", "a\nb", vec![v(&["a"]), v(&["b"])]),
            (
                "no spaces",
                "a&&b;c|d",
                vec![v(&["a"]), v(&["b"]), v(&["c"]), v(&["d"])],
            ),
        ];
        for (label, command, expected) in cases {
            assert_eq!(&split_segments(command), expected, "{label}");
        }
    }

    #[test]
    fn keeps_operators_inside_quotes_and_escapes() {
        let cases: &[(&str, &str, Vec<Vec<String>>)] = &[
            (
                "double quotes",
                r#"echo "a && b""#,
                vec![v(&["echo", "a && b"])],
            ),
            ("single quotes", "echo 'a; b'", vec![v(&["echo", "a; b"])]),
            ("backslash", r"echo a\;b", vec![v(&["echo", "a;b"])]),
            (
                "escaped quote",
                r#"echo "a\" && b""#,
                vec![v(&["echo", "a\" && b"])],
            ),
        ];
        for (label, command, expected) in cases {
            assert_eq!(&split_segments(command), expected, "{label}");
        }
    }

    #[test]
    fn keeps_substitutions_and_redirects_whole() {
        let cases: &[(&str, &str, Vec<Vec<String>>)] = &[
            (
                "command substitution",
                "echo $(a && b) c",
                vec![v(&["echo", "$(a", "&&", "b)", "c"])],
            ),
            ("backticks", "echo `a; b`", vec![v(&["echo", "`a;", "b`"])]),
            (
                "fd redirect",
                "a 2>&1 && b",
                vec![v(&["a", "2>&1"]), v(&["b"])],
            ),
            (
                "both redirect",
                "a &> out; b",
                vec![v(&["a", "&>", "out"]), v(&["b"])],
            ),
        ];
        for (label, command, expected) in cases {
            assert_eq!(&split_segments(command), expected, "{label}");
        }
    }

    #[test]
    fn skips_heredoc_bodies() {
        let cases: &[(&str, &str, Vec<Vec<String>>)] = &[
            (
                "plain",
                "cat <<EOF\na && b\nEOF\nnext",
                vec![v(&["cat", "<<EOF"]), v(&["next"])],
            ),
            (
                "quoted word",
                "cat > f <<'EOF'\nx; y\nEOF\nnext",
                vec![v(&["cat", ">", "f", "<<EOF"]), v(&["next"])],
            ),
            (
                "dash strips tabs",
                "cat <<-EOF\n\tx; y\n\tEOF\nnext",
                vec![v(&["cat", "<<-EOF"]), v(&["next"])],
            ),
            (
                "command continues after the delimiter",
                "cat <<EOF && a\nbody\nEOF\nb",
                vec![v(&["cat", "<<EOF"]), v(&["a"]), v(&["b"])],
            ),
            (
                "unterminated body runs to the end",
                "cat <<EOF\nx; y",
                vec![v(&["cat", "<<EOF"])],
            ),
            (
                "here-string is not a heredoc",
                "cat <<< x\ny",
                vec![v(&["cat", "<<<", "x"]), v(&["y"])],
            ),
        ];
        for (label, command, expected) in cases {
            assert_eq!(&split_segments(command), expected, "{label}");
        }
    }

    #[test]
    fn drops_empty_segments() {
        assert_eq!(split_segments("a &"), vec![v(&["a"])]);
        assert_eq!(split_segments(";; a ;"), vec![v(&["a"])]);
        assert_eq!(split_segments(""), Vec::<Vec<String>>::new());
    }

    #[test]
    fn falls_back_to_whitespace_on_unbalanced_quotes() {
        assert_eq!(
            split_segments("echo 'oops && b"),
            vec![v(&["echo", "'oops", "&&", "b"])]
        );
    }

    #[test]
    fn nested_substitutions_stay_whole() {
        assert_eq!(
            split_segments("echo $(a $(b && c) && d) && next"),
            vec![
                v(&["echo", "$(a", "$(b", "&&", "c)", "&&", "d)"]),
                v(&["next"])
            ]
        );
    }

    #[test]
    fn only_dollar_paren_groups_protect_operators() {
        assert_eq!(
            split_segments("x (a && b) && c"),
            vec![v(&["x", "(a"]), v(&["b)"]), v(&["c"])]
        );
    }

    #[test]
    fn a_stray_close_paren_is_text() {
        assert_eq!(split_segments("a ) && b"), vec![v(&["a", ")"]), v(&["b"])]);
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn never_panics_on_shell_special_input(command in r#"[a-z $()`'"\\;&|<>\n\t=-]{0,60}"#) {
            let _ = split_segments(&command);
        }

        #[test]
        fn plain_words_split_at_every_operator(
            words in prop::collection::vec("[a-z][a-z0-9]{0,6}", 1..6),
            ops in prop::collection::vec(
                prop::sample::select(vec![" && ", " || ", "; ", " | ", " & ", "\n", ";", "&&"]),
                5,
            ),
        ) {
            let mut command = words[0].clone();
            for (word, op) in words[1..].iter().zip(&ops) {
                command.push_str(op);
                command.push_str(word);
            }
            let expected: Vec<Vec<String>> = words.iter().map(|w| vec![w.clone()]).collect();
            prop_assert_eq!(split_segments(&command), expected);
        }

        #[test]
        fn substitutions_nest_to_any_depth(depth in 1usize..6) {
            let command = format!(
                "echo {}a && b{} && next",
                "$(".repeat(depth),
                ")".repeat(depth)
            );
            let segments = split_segments(&command);
            prop_assert_eq!(segments.len(), 2);
            prop_assert_eq!(&segments[1], &vec!["next".to_owned()]);
        }

        #[test]
        fn heredoc_bodies_never_leak_segments(
            prefix in "[a-z]{0,8}",
            body in "[a-z<;& |]{0,12}",
        ) {
            let command = format!("{prefix} <<EOF\n{body}\nEOF\nnext");
            let mut first = Vec::new();
            if !prefix.is_empty() {
                first.push(prefix);
            }
            first.push("<<EOF".to_owned());
            prop_assert_eq!(split_segments(&command), vec![first, vec!["next".to_owned()]]);
        }
    }
}
