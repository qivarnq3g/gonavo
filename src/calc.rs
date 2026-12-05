use crate::i18n::{Language, strings};
use crate::launcher::{Candidate, Kind};
use std::ffi::OsString;

#[derive(Clone, PartialEq)]
enum Token {
    Number(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
}

fn looks_like_date(text: &str) -> bool {
    if text.contains(char::is_whitespace) {
        return false;
    }
    for sep in ['-', '/'] {
        let parts: Vec<&str> = text.split(sep).collect();
        if parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        {
            let lengths = [parts[0].len(), parts[1].len(), parts[2].len()];
            if (lengths[0] == 4 && lengths[1] <= 2 && lengths[2] <= 2)
                || (lengths[2] == 4 && lengths[0] <= 2 && lengths[1] <= 2)
            {
                return true;
            }
        }
    }
    false
}

fn tokenize(input: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = input.chars().collect();
    let mut index = 0;
    let mut tokens = Vec::new();
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            index += 1;
            continue;
        }
        match ch {
            '+' => {
                tokens.push(Token::Plus);
                index += 1;
            }
            '-' | '\u{2212}' => {
                tokens.push(Token::Minus);
                index += 1;
            }
            '*' => {
                if chars.get(index + 1) == Some(&'*') {
                    tokens.push(Token::Caret);
                    index += 2;
                } else {
                    tokens.push(Token::Star);
                    index += 1;
                }
            }
            '\u{00D7}' => {
                tokens.push(Token::Star);
                index += 1;
            }
            '/' | '\u{00F7}' => {
                tokens.push(Token::Slash);
                index += 1;
            }
            '%' => {
                tokens.push(Token::Percent);
                index += 1;
            }
            '^' => {
                tokens.push(Token::Caret);
                index += 1;
            }
            '(' => {
                tokens.push(Token::LParen);
                index += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                index += 1;
            }
            c if c.is_ascii_digit() || c == '.' => {
                let start = index;
                let mut dot = false;
                let mut digits = 0usize;
                while index < chars.len() {
                    let next = chars[index];
                    if next.is_ascii_digit() {
                        digits += 1;
                        index += 1;
                    } else if next == '.' && !dot {
                        dot = true;
                        index += 1;
                    } else {
                        break;
                    }
                }
                if digits == 0 {
                    return None;
                }
                let slice: String = chars[start..index].iter().collect();
                let value = slice.parse::<f64>().ok()?;
                tokens.push(Token::Number(value));
            }
            c if c.is_ascii_alphabetic() => {
                let start = index;
                while index < chars.len() && chars[index].is_ascii_alphabetic() {
                    index += 1;
                }
                let word: String = chars[start..index]
                    .iter()
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                tokens.push(Token::Ident(word));
            }
            _ => return None,
        }
    }
    Some(tokens)
}

struct Parser<'a> {
    tokens: &'a [Token],
    position: usize,
    has_op: bool,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Self {
            tokens,
            position: 0,
            has_op: false,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn peek_next(&self) -> Option<&Token> {
        self.tokens.get(self.position + 1)
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut value = self.parse_term()?;
        while let Some(token) = self.peek() {
            match token {
                Token::Plus => {
                    self.position += 1;
                    self.has_op = true;
                    value += self.parse_term()?;
                }
                Token::Minus => {
                    self.position += 1;
                    self.has_op = true;
                    value -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Some(value)
    }

    fn parse_term(&mut self) -> Option<f64> {
        let mut value = self.parse_power()?;
        while let Some(token) = self.peek() {
            match token {
                Token::Star => {
                    self.position += 1;
                    self.has_op = true;
                    value *= self.parse_power()?;
                }
                Token::Slash => {
                    self.position += 1;
                    self.has_op = true;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    value /= rhs;
                }
                Token::Percent => {
                    self.position += 1;
                    self.has_op = true;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    value %= rhs;
                }
                _ => break,
            }
        }
        Some(value)
    }

    fn parse_power(&mut self) -> Option<f64> {
        let base = self.parse_unary()?;
        if matches!(self.peek(), Some(Token::Caret)) {
            self.position += 1;
            self.has_op = true;
            let exponent = self.parse_power()?;
            Some(base.powf(exponent))
        } else {
            Some(base)
        }
    }

    fn parse_unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(Token::Plus) => {
                self.position += 1;
                self.parse_unary()
            }
            Some(Token::Minus) => {
                self.position += 1;
                Some(-self.parse_unary()?)
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Option<f64> {
        let mut value = self.parse_primary()?;
        while matches!(self.peek(), Some(Token::Percent))
            && !matches!(
                self.peek_next(),
                Some(Token::Number(_) | Token::Ident(_) | Token::LParen)
            )
        {
            self.position += 1;
            self.has_op = true;
            value /= 100.0;
        }
        Some(value)
    }

    fn parse_primary(&mut self) -> Option<f64> {
        match self.peek()?.clone() {
            Token::Number(value) => {
                self.position += 1;
                Some(value)
            }
            Token::LParen => {
                self.position += 1;
                let value = self.parse_expr()?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return None;
                }
                self.position += 1;
                Some(value)
            }
            Token::Ident(name) => {
                self.position += 1;
                if name == "pi" && !matches!(self.peek(), Some(Token::LParen)) {
                    return Some(std::f64::consts::PI);
                }
                if !matches!(self.peek(), Some(Token::LParen)) {
                    return None;
                }
                self.position += 1;
                let arg = self.parse_expr()?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return None;
                }
                self.position += 1;
                self.has_op = true;
                match name.as_str() {
                    "sqrt" if arg >= 0.0 => Some(arg.sqrt()),
                    "abs" => Some(arg.abs()),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

fn format_number(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let abs = value.abs();
    if abs < 1e-12 {
        return Some("0".to_owned());
    }
    if (1e-9..1e15).contains(&abs) {
        let mut text = format!("{value:.10}");
        if text.contains('.') {
            while text.ends_with('0') {
                text.pop();
            }
            if text.ends_with('.') {
                text.pop();
            }
        }
        if text == "-0" {
            return Some("0".to_owned());
        }
        Some(text)
    } else {
        Some(format!("{value:e}"))
    }
}

pub fn evaluate(query: &str) -> Option<String> {
    let trimmed = query.trim();
    let trimmed = trimmed
        .strip_prefix('=')
        .or_else(|| trimmed.strip_suffix('='))
        .unwrap_or(trimmed)
        .trim();
    if trimmed.is_empty() || looks_like_date(trimmed) {
        return None;
    }
    let tokens = tokenize(trimmed)?;
    if tokens.is_empty() {
        return None;
    }
    let mut parser = Parser::new(&tokens);
    let value = parser.parse_expr()?;
    if parser.position != tokens.len() || !parser.has_op {
        return None;
    }
    format_number(value)
}

pub fn candidate(query: &str, lang: Language) -> Option<Candidate> {
    let answer = evaluate(query)?;
    Some(Candidate {
        name: format!("= {answer}"),
        detail: strings(lang).calc_detail.to_owned(),
        kind: Kind::Calc,
        target: OsString::from(answer),
        shell_item: None,
        keywords: "",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_arithmetic_precedence_percentages_and_functions() {
        assert_eq!(evaluate("12+34").as_deref(), Some("46"));
        assert_eq!(evaluate("12 + 34 =").as_deref(), Some("46"));
        assert_eq!(evaluate("= (2 + 3) * 4").as_deref(), Some("20"));
        assert_eq!(evaluate("0.1 + 0.2").as_deref(), Some("0.3"));
        assert_eq!(evaluate("10 / 4").as_deref(), Some("2.5"));
        assert_eq!(evaluate("2 ^ 10").as_deref(), Some("1024"));
        assert_eq!(evaluate("2 ** 3 ** 2").as_deref(), Some("512"));
        assert_eq!(evaluate("200 * 15%").as_deref(), Some("30"));
        assert_eq!(evaluate("15% * 200").as_deref(), Some("30"));
        assert_eq!(evaluate("17 % 5").as_deref(), Some("2"));
        assert_eq!(evaluate("sqrt(144)").as_deref(), Some("12"));
        assert_eq!(evaluate("abs(-42.5)").as_deref(), Some("42.5"));
        assert_eq!(evaluate("2026 - 12 - 5").as_deref(), Some("2009"));
    }

    #[test]
    fn rejects_plain_numbers_dates_invalid_expressions_and_division_by_zero() {
        assert_eq!(evaluate("2026"), None);
        assert_eq!(evaluate("-5"), None);
        assert_eq!(evaluate("2026-12-05"), None);
        assert_eq!(evaluate("05/12/2026"), None);
        assert_eq!(evaluate("1080x1920"), None);
        assert_eq!(evaluate("1 / 0"), None);
        assert_eq!(evaluate("sqrt(-1)"), None);
        assert_eq!(evaluate("pi"), None);
        assert_eq!(evaluate("bao cao"), None);
    }
}
