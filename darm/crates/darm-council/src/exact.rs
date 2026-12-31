//! Questions a program answers better than any model: arithmetic.
//!
//! The whole question must parse. Anything unfamiliar, ambiguous (`9/11`,
//! `2024-12-30`), too large or undefined is left to the models. Numbers are
//! exact fractions throughout.

/// Longest question considered, in characters. Also bounds nesting.
const MAX_CHARS: usize = 200;
const MAX_POWER: i128 = 64;

/// An exact fraction in lowest terms with a positive denominator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exact {
    num: i128,
    den: i128,
}

fn gcd(a: i128, b: i128) -> i128 {
    if b == 0 { a } else { gcd(b, a % b) }
}

impl Exact {
    fn new(num: i128, den: i128) -> Option<Self> {
        if den == 0 || num == i128::MIN || den == i128::MIN {
            return None;
        }
        let shared = gcd(num.abs(), den.abs()) * den.signum();
        Some(Self {
            num: num / shared,
            den: den / shared,
        })
    }

    /// A decimal such as `1,000.25`; commas only between groups of three.
    fn parse(text: &str) -> Option<Self> {
        let (whole, part) = text.split_once('.').unwrap_or((text, ""));
        let mut groups = whole.split(',');
        let first = groups.next()?;
        let grouped = whole.contains(',');
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(first)
            || (grouped && first.len() > 3)
            || !groups.all(|g| g.len() == 3 && digits(g))
            || (text.contains('.') && !digits(part))
            || part.len() > 12
        {
            return None;
        }
        let num = format!("{}{part}", whole.replace(',', "")).parse().ok()?;
        Self::new(num, 10i128.checked_pow(u32::try_from(part.len()).ok()?)?)
    }

    fn apply(self, op: Op, other: Self) -> Option<Self> {
        let (a, b) = (self, other);
        match op {
            Op::Add | Op::Sub => {
                let left = a.num.checked_mul(b.den)?;
                let right = b.num.checked_mul(a.den)?;
                let num = if op == Op::Add {
                    left.checked_add(right)?
                } else {
                    left.checked_sub(right)?
                };
                Self::new(num, a.den.checked_mul(b.den)?)
            }
            Op::Mul => Self::new(a.num.checked_mul(b.num)?, a.den.checked_mul(b.den)?),
            Op::Div => Self::new(a.num.checked_mul(b.den)?, a.den.checked_mul(b.num)?),
            Op::Pow => {
                if b.den != 1 || !(0..=MAX_POWER).contains(&b.num) {
                    return None;
                }
                let power = u32::try_from(b.num).ok()?;
                Self::new(a.num.checked_pow(power)?, a.den.checked_pow(power)?)
            }
            Op::PercentOf => a.apply(Op::Mul, b)?.apply(Op::Div, Self::new(100, 1)?),
        }
    }

    /// Whether `answer` ends on this number, as answers to sums do.
    pub fn agrees(self, answer: &str) -> bool {
        let is_part = |c: char| c.is_ascii_digit() || matches!(c, '.' | ',');
        let Some(end) = answer.rfind(|c: char| c.is_ascii_digit()) else {
            return false;
        };
        let end = end + 1;
        let start = answer[..end].rfind(|c: char| !is_part(c)).map_or(0, |i| {
            i + answer[i..].chars().next().map_or(1, char::len_utf8)
        });
        let before = answer[..start].chars().next_back();
        let said = Self::parse(answer[start..end].trim_start_matches([',', '.']));
        said.is_some_and(|said| {
            let negative = matches!(before, Some('-' | '\u{2212}'));
            said.num == if negative { -self.num } else { self.num } && said.den == self.den
        })
    }
}

impl std::fmt::Display for Exact {
    /// An integer, a finite decimal, or a rounded decimal with its fraction.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.num < 0 { "-" } else { "" };
        const SHOWN: u128 = 1_000_000;
        let num = self.num.unsigned_abs();
        let den = self.den.unsigned_abs();
        let mut rest = num % den;
        let mut decimals = String::new();
        while rest != 0 && decimals.len() < 12 {
            let Some(next) = rest.checked_mul(10) else {
                return write!(f, "{sign}{num}/{den}");
            };
            decimals.push_str(&(next / den).to_string());
            rest = next % den;
        }
        let whole = num / den;
        if decimals.is_empty() {
            write!(f, "{sign}{whole}")
        } else if rest == 0 {
            write!(f, "{sign}{whole}.{decimals}")
        } else if let Some(scaled) = num.checked_mul(SHOWN) {
            let up = u128::from(scaled % den >= den - scaled % den);
            let near = scaled / den + up;
            let (whole, part) = (near / SHOWN, near % SHOWN);
            write!(f, "{sign}{num}/{den} (about {sign}{whole}.{part:06})")
        } else {
            write!(f, "{sign}{num}/{den}")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    /// `15% of 80`, which is one value wherever it stands.
    PercentOf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    Number(Exact),
    Op(Op),
    Open,
    Close,
}

/// Openings that only ask for the value of what follows.
const OPENINGS: [&str; 11] = [
    "please ",
    "can you ",
    "what is ",
    "what's ",
    "whats ",
    "how much is ",
    "calculate ",
    "compute ",
    "evaluate ",
    "work out ",
    "the value of ",
];

/// Phrases as symbols, longest first where one contains another. A percentage
/// has no symbol of its own, since `%` can also mean the remainder.
const PHRASES: [(&str, &str); 12] = [
    (" to the power of ", " ^ "),
    (" multiplied by ", " * "),
    (" divided by ", " / "),
    (" percent of ", " \u{1} "),
    ("% of ", " \u{1} "),
    (" squared", " ^ 2 "),
    (" cubed", " ^ 3 "),
    (" times ", " * "),
    (" plus ", " + "),
    (" minus ", " - "),
    (" x ", " * "),
    ("**", "^"),
];

fn expression(question: &str) -> Option<String> {
    if question.chars().count() > MAX_CHARS || question.contains('\u{1}') {
        return None;
    }
    let mut text = question.trim().to_lowercase();
    let end = text.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '?' | '.' | '='));
    text.truncate(end.len());
    let mut rest = text.as_str();
    while let Some(shorter) = OPENINGS.iter().find_map(|o| rest.strip_prefix(o)) {
        rest = shorter.trim_start();
    }
    let mut text = format!("{rest} ");
    for (phrase, symbol) in PHRASES {
        text = text.replace(phrase, symbol);
    }
    Some(text)
}

/// `None` for anything but numbers, operators and brackets, and for text whose
/// only operators could be a date, a phone number or `24/7`.
fn tokens(text: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = text.chars().collect();
    let mut found = Vec::new();
    let mut plain = false;
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if c.is_ascii_digit() {
            let start = at;
            while at < chars.len() && (chars[at].is_ascii_digit() || matches!(chars[at], '.' | ','))
            {
                at += 1;
            }
            let number: String = chars[start..at].iter().collect();
            found.push(Token::Number(Exact::parse(&number)?));
            continue;
        }
        let spaced = at > 0 && chars[at - 1] == ' ' && chars.get(at + 1) == Some(&' ');
        let op = match c {
            ' ' => {
                at += 1;
                continue;
            }
            '(' => Token::Open,
            ')' => Token::Close,
            '+' => Token::Op(Op::Add),
            '-' | '\u{2212}' => Token::Op(Op::Sub),
            '*' | '\u{d7}' => Token::Op(Op::Mul),
            '/' | '\u{f7}' => Token::Op(Op::Div),
            '^' => Token::Op(Op::Pow),
            '\u{1}' => Token::Op(Op::PercentOf),
            _ => return None,
        };
        plain |= matches!(op, Token::Op(_)) && (spaced || !matches!(c, '-' | '/'));
        found.push(op);
        at += 1;
    }
    plain.then_some(found)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

impl Parser {
    fn take(&mut self, wanted: &[Op]) -> Option<Op> {
        match self.tokens.get(self.at) {
            Some(Token::Op(op)) if wanted.contains(op) => {
                self.at += 1;
                Some(*op)
            }
            _ => None,
        }
    }

    fn sum(&mut self) -> Option<Exact> {
        let mut value = self.product()?;
        while let Some(op) = self.take(&[Op::Add, Op::Sub]) {
            value = value.apply(op, self.product()?)?;
        }
        Some(value)
    }

    fn product(&mut self) -> Option<Exact> {
        let mut value = self.signed()?;
        while let Some(op) = self.take(&[Op::Mul, Op::Div]) {
            value = value.apply(op, self.signed()?)?;
        }
        Some(value)
    }

    /// `-3 ^ 2` is `-(3 ^ 2)`, as in mathematics.
    fn signed(&mut self) -> Option<Exact> {
        if self.take(&[Op::Sub]).is_some() {
            let value = self.signed()?;
            return Exact::new(value.num.checked_neg()?, value.den);
        }
        let base = self.atom()?;
        match self.take(&[Op::Pow, Op::PercentOf]) {
            Some(op) => base.apply(op, self.signed()?),
            None => Some(base),
        }
    }

    fn atom(&mut self) -> Option<Exact> {
        let token = *self.tokens.get(self.at)?;
        self.at += 1;
        match token {
            Token::Number(value) => Some(value),
            Token::Open => {
                let value = self.sum()?;
                let closed = self.tokens.get(self.at) == Some(&Token::Close);
                self.at += 1;
                closed.then_some(value)
            }
            _ => None,
        }
    }
}

/// The exact value, if the whole question is arithmetic.
pub fn solve(question: &str) -> Option<Exact> {
    let tokens = tokens(&expression(question)?)?;
    let mut parser = Parser { tokens, at: 0 };
    let value = parser.sum()?;
    (parser.at == parser.tokens.len()).then_some(value)
}
