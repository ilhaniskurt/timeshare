/// One command of a shell line.
#[derive(Debug, PartialEq, Eq)]
pub struct ShellCommand {
    pub words: Vec<String>,
    /// Scripts that run in a child shell before or instead of the words: a `( )` at the start
    /// of the command, `$( )`, `<( )`, `>( )` and backticks, outermost only.
    pub child_scripts: Vec<String>,
}

/// Words that may come before a command in its segment, as in `if dotnet run; then …`.
pub const COMMAND_KEYWORDS: &[&str] = &[
    "!", "{", "if", "then", "elif", "else", "while", "until", "do", "time",
];

/// Splits a shell command line into commands.
///
/// Commands end at an unquoted `&&`, `||`, `;`, `|`, `&` or newline outside a group. Text
/// inside `$(...)` and backticks is kept whole in the words. Empty commands are dropped.
pub fn split_commands(command: &str) -> Vec<ShellCommand> {
    split_raw(command)
        .into_iter()
        .map(|(segment, child_scripts)| ShellCommand {
            words: tokenize(&segment),
            child_scripts,
        })
        .filter(|c| !c.words.is_empty() || !c.child_scripts.is_empty())
        .collect()
}

/// The words of each command, without the commands that have none.
#[cfg(test)]
fn split_segments(command: &str) -> Vec<Vec<String>> {
    split_commands(command)
        .into_iter()
        .map(|c| c.words)
        .filter(|words| !words.is_empty())
        .collect()
}

fn tokenize(segment: &str) -> Vec<String> {
    shell_words::split(segment)
        .unwrap_or_else(|_| segment.split_whitespace().map(String::from).collect())
}

fn split_raw(command: &str) -> Vec<(String, Vec<String>)> {
    let chars: Vec<char> = command.chars().collect();
    let mut splitter = Splitter {
        chars: &chars,
        i: 0,
        quote: Quote::None,
        backtick: false,
        groups: Vec::new(),
        body_start: 0,
        subshell_mark: None,
        heredocs: Vec::new(),
        current: String::new(),
        child_scripts: Vec::new(),
        segments: Vec::new(),
    };
    while let Some(c) = splitter.peek(0) {
        splitter.step(c);
    }
    splitter.end_segment();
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
    /// The quote state outside each open `$(`, `<(`, `>(` or `(`.
    groups: Vec<Quote>,
    /// Where the body of the outermost open group or backtick pair starts.
    body_start: usize,
    /// Length of `current` before the outermost group, when that group is a subshell: its
    /// text is a child script, not words of the command.
    subshell_mark: Option<usize>,
    /// Delimiter and `<<-` flag of each heredoc whose body starts after the next newline.
    heredocs: Vec<(String, bool)>,
    current: String,
    child_scripts: Vec<String>,
    segments: Vec<(String, Vec<String>)>,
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

    fn depth(&self) -> usize {
        self.groups.len() + usize::from(self.backtick)
    }

    fn end_segment(&mut self) {
        let segment = std::mem::take(&mut self.current);
        let scripts = std::mem::take(&mut self.child_scripts);
        self.segments.push((segment, scripts));
    }

    fn step(&mut self, c: char) {
        match self.quote {
            Quote::None | Quote::Double if c == '\\' => return self.keep(2),
            Quote::None => return self.step_unquoted(c),
            Quote::Double if c == '`' => return self.toggle_backtick(),
            Quote::Double if c == '$' && self.peek(1) == Some('(') => {
                return self.open_group(2, false);
            }
            Quote::Single if c == '\'' => self.quote = Quote::None,
            Quote::Double if c == '"' => self.quote = Quote::None,
            Quote::Single | Quote::Double => {}
        }
        self.keep(1);
    }

    fn step_unquoted(&mut self, c: char) {
        let next = self.peek(1);
        match (c, next) {
            ('\'', _) => self.quote = Quote::Single,
            ('"', _) => self.quote = Quote::Double,
            ('`', _) => return self.toggle_backtick(),
            ('$' | '<' | '>', Some('(')) => return self.open_group(2, false),
            ('(', _) if !self.groups.is_empty() => return self.open_group(1, false),
            ('(', _) if self.depth() == 0 && self.at_command_start() => {
                return self.open_group(1, true);
            }
            (')', _) if !self.groups.is_empty() => return self.close_group(),
            ('<', Some('<')) if self.depth() == 0 => return self.take_heredoc(),
            _ => {
                if self.depth() == 0 && self.take_operator(c, next) {
                    return;
                }
            }
        }
        self.keep(1);
    }

    /// Whether the segment so far holds only keywords, so a `(` here opens a subshell.
    fn at_command_start(&self) -> bool {
        self.current
            .split_whitespace()
            .all(|word| COMMAND_KEYWORDS.contains(&word))
    }

    fn open_group(&mut self, width: usize, subshell: bool) {
        if self.depth() == 0 {
            self.body_start = self.i + width;
            self.subshell_mark = subshell.then_some(self.current.len());
        }
        self.groups.push(self.quote);
        self.quote = Quote::None;
        self.keep(width);
    }

    fn close_group(&mut self) {
        self.quote = self.groups.pop().unwrap_or(Quote::None);
        if self.depth() == 0 {
            self.take_body();
            if let Some(mark) = self.subshell_mark.take() {
                self.current.truncate(mark);
                self.i += 1;
                return;
            }
        }
        self.keep(1);
    }

    fn toggle_backtick(&mut self) {
        if self.backtick {
            self.backtick = false;
            if self.depth() == 0 {
                self.take_body();
            }
        } else {
            if self.depth() == 0 {
                self.body_start = self.i + 1;
                self.subshell_mark = None;
            }
            self.backtick = true;
        }
        self.keep(1);
    }

    /// Records the text from `body_start` to the current char as a child script.
    fn take_body(&mut self) {
        let body = self.chars.get(self.body_start..self.i).unwrap_or_default();
        self.child_scripts.push(body.iter().collect());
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
        self.end_segment();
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

    fn cmd(words: &[&str], scripts: &[&str]) -> ShellCommand {
        ShellCommand {
            words: v(words),
            child_scripts: v(scripts),
        }
    }

    #[test]
    fn child_shells_are_child_scripts() {
        let cases: &[(&str, &str, Vec<ShellCommand>)] = &[
            (
                "subshell",
                "(a && b) && c",
                vec![cmd(&[], &["a && b"]), cmd(&["c"], &[])],
            ),
            (
                "subshell with redirects",
                "(nohup a > log 2>&1 &) ; b",
                vec![cmd(&[], &["nohup a > log 2>&1 &"]), cmd(&["b"], &[])],
            ),
            (
                "subshell after a keyword",
                "if (a); then b; fi",
                vec![
                    cmd(&["if"], &["a"]),
                    cmd(&["then", "b"], &[]),
                    cmd(&["fi"], &[]),
                ],
            ),
            ("nested subshell", "( (a) )", vec![cmd(&[], &[" (a) "])]),
            (
                "command substitution",
                "x=$(a && b) c",
                vec![cmd(&["x=$(a", "&&", "b)", "c"], &["a && b"])],
            ),
            (
                "outermost substitution only",
                "echo $(a $(b))",
                vec![cmd(&["echo", "$(a", "$(b))"], &["a $(b)"])],
            ),
            (
                "substitution in double quotes",
                r#"echo "$(a "b c")""#,
                vec![cmd(&["echo", "$(a b", "c)"], &[r#"a "b c""#])],
            ),
            (
                "backticks",
                "echo `a; b` \"`c`\"",
                vec![cmd(&["echo", "`a;", "b`", "`c`"], &["a; b", "c"])],
            ),
            (
                "process substitution",
                "diff <(a) >(b)",
                vec![cmd(&["diff", "<(a)", ">(b)"], &["a", "b"])],
            ),
            (
                "arithmetic",
                "echo $((1 + 2))",
                vec![cmd(&["echo", "$((1", "+", "2))"], &["(1 + 2)"])],
            ),
            (
                "single quotes hide everything",
                "echo '$(a) `b` (c)'",
                vec![cmd(&["echo", "$(a) `b` (c)"], &[])],
            ),
        ];
        for (label, command, expected) in cases {
            assert_eq!(&split_commands(command), expected, "{label}");
        }
    }

    #[test]
    fn an_unclosed_group_keeps_its_text_as_words() {
        assert_eq!(split_commands("echo $(a"), vec![cmd(&["echo", "$(a"], &[])]);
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
        fn a_subshell_body_is_its_child_script(
            words in prop::collection::vec("[a-z][a-z0-9]{0,6}", 1..5),
            ops in prop::collection::vec(prop::sample::select(vec![" && ", " | ", "; ", " & "]), 4),
            depth in 1usize..5,
        ) {
            let mut body = words[0].clone();
            for (word, op) in words[1..].iter().zip(&ops) {
                body.push_str(op);
                body.push_str(word);
            }
            let command = format!("{}{body}{} && next", "(".repeat(depth), ")".repeat(depth));
            let inner = format!("{}{body}{}", "(".repeat(depth - 1), ")".repeat(depth - 1));
            prop_assert_eq!(
                split_commands(&command),
                vec![
                    ShellCommand { words: Vec::new(), child_scripts: vec![inner] },
                    ShellCommand { words: vec!["next".to_owned()], child_scripts: Vec::new() },
                ]
            );
        }

        #[test]
        fn child_scripts_are_shorter_than_the_command(command in r#"[a-z $()`'"\\;&|<>\n\t=-]{0,60}"#) {
            for c in split_commands(&command) {
                for script in c.child_scripts {
                    prop_assert!(script.len() < command.len());
                }
            }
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
