//! Port conflict patterns matched against the child's log.

/// Whether `text` contains `pattern`. A pattern is literal text in which `\d+` matches
/// one or more digits and `\c` matches the character `c`. This covers the runtimes'
/// conflict patterns without a regex engine.
pub(super) fn log_matches(pattern: &str, text: &str) -> bool {
    let tokens = pattern_tokens(pattern);
    let chars: Vec<char> = text.chars().collect();
    (0..=chars.len()).any(|start| match_at(&tokens, &chars[start..]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    Char(char),
    Digits,
}

fn pattern_tokens(pattern: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            tokens.push(Token::Char(c));
            continue;
        }
        match chars.next() {
            Some('d') if chars.peek() == Some(&'+') => {
                chars.next();
                tokens.push(Token::Digits);
            }
            Some(escaped) => tokens.push(Token::Char(escaped)),
            None => tokens.push(Token::Char('\\')),
        }
    }
    tokens
}

fn match_at(tokens: &[Token], text: &[char]) -> bool {
    match tokens.split_first() {
        None => true,
        Some((Token::Char(c), rest)) => text.first() == Some(c) && match_at(rest, &text[1..]),
        Some((Token::Digits, rest)) => {
            let n = text.iter().take_while(|c| c.is_ascii_digit()).count();
            (1..=n).rev().any(|k| match_at(rest, &text[k..]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::log_matches;

    #[test]
    fn conflict_patterns_match_literal_text_and_digits() {
        assert!(log_matches(
            "EADDRINUSE",
            "Error: listen EADDRINUSE :::3000"
        ));
        assert!(log_matches(
            r"Port \d+ is already in use",
            "Port 5173 is already in use"
        ));
        assert!(!log_matches(
            r"Port \d+ is already in use",
            "Port  is already in use"
        ));
        assert!(log_matches(r"a\.b", "xa.by"));
        assert!(!log_matches("address already in use", "address in use"));
    }
}
