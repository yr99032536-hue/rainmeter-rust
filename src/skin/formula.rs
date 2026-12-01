use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    rc::Rc,
};

pub(super) struct RandomNumbers {
    low: i32,
    high: i32,
    unique: bool,
    updated: bool,
    remaining: RefCell<Vec<i32>>,
    seed: RandomState,
    counter: Cell<u64>,
}

impl RandomNumbers {
    fn index(&self, range: u64) -> u64 {
        let cutoff = range.wrapping_neg() % range;
        loop {
            let counter = self.counter.get();
            self.counter.set(counter.wrapping_add(1));
            let sample = self.seed.hash_one(counter);
            if sample >= cutoff {
                return sample % range;
            }
        }
    }

    fn next(&self) -> f64 {
        if self.low >= self.high {
            return f64::from(self.low);
        }
        let range = (i64::from(self.high) - i64::from(self.low) + 1) as u64;
        if self.unique && range <= 65535 {
            let mut remaining = self.remaining.borrow_mut();
            if remaining.is_empty() {
                remaining.extend(self.low..=self.high);
            }
            let index = self.index(remaining.len() as u64) as usize;
            return f64::from(remaining.swap_remove(index));
        }
        (i64::from(self.low) + self.index(range) as i64) as f64
    }
}

// Measure references are bound once. Reading a preceding measure sees its current update;
// reading a later measure (or the Calc itself) sees its last completed update.
pub(super) enum Expression {
    Literal(f64),
    Random(Rc<RandomNumbers>),
    Counter,
    Measure(usize, bool),
    Unary(fn(f64) -> f64, Box<Expression>),
    Binary(fn(f64, f64) -> f64, Box<(Expression, Expression)>),
    Conditional(Box<(Expression, Expression, Expression)>),
}

impl Expression {
    pub(super) fn parse(source: &str, measures: &HashMap<String, usize>) -> Result<Self, String> {
        Self::parse_with(source, measures, None)
    }

    pub(super) fn calc(
        source: &str,
        measures: &HashMap<String, usize>,
        options: &super::Options,
    ) -> Result<Self, String> {
        if !source
            .as_bytes()
            .windows(6)
            .any(|w| w.eq_ignore_ascii_case(b"random"))
        {
            return Self::parse(source, measures);
        }
        let random = Rc::new(RandomNumbers {
            low: super::integer_option(options, "lowbound", 0)?,
            high: super::integer_option(options, "highbound", 100)?,
            unique: super::integer_option(options, "uniquerandom", 0)? != 0,
            updated: super::integer_option(options, "updaterandom", 0)? != 0,
            remaining: RefCell::default(),
            seed: RandomState::new(),
            counter: Cell::new(0),
        });
        Self::parse_with(source, measures, Some(random))
    }

    fn parse_with(
        source: &str,
        measures: &HashMap<String, usize>,
        random: Option<Rc<RandomNumbers>>,
    ) -> Result<Self, String> {
        let mut parser = Parser {
            random,
            input: source.trim(),
            measures,
            depth: 0,
            nodes: 0,
        };
        let result = parser.expression(0)?;
        if !parser.input.trim().is_empty() {
            return Err(format!("unexpected formula suffix {:?}", parser.input));
        }
        Ok(result)
    }

    pub(super) fn value(&self, counter: f64, measure: &impl Fn(usize, bool) -> f64) -> f64 {
        match self {
            Self::Literal(value) => *value,
            Self::Counter => counter,
            Self::Random(source) => source.next(),
            Self::Measure(index, bracketed) => measure(*index, *bracketed),
            Self::Unary(op, arg) => op(arg.value(counter, measure)),
            Self::Binary(op, args) => op(
                args.0.value(counter, measure),
                args.1.value(counter, measure),
            ),
            Self::Conditional(args) => {
                if args.0.value(counter, measure) != 0.0 {
                    args.1.value(counter, measure)
                } else {
                    args.2.value(counter, measure)
                }
            }
        }
    }

    fn unary(op: fn(f64) -> f64, arg: Self) -> Self {
        match arg {
            Self::Literal(value) => Self::Literal(op(value)),
            _ => Self::Unary(op, Box::new(arg)),
        }
    }

    fn binary(op: fn(f64, f64) -> f64, left: Self, right: Self) -> Self {
        match (left, right) {
            (Self::Literal(a), Self::Literal(b)) => Self::Literal(op(a, b)),
            args => Self::Binary(op, Box::new(args)),
        }
    }
}

pub(super) fn number(source: &str) -> Result<f64, String> {
    if let Ok(value) = source.parse::<f64>()
        && value.is_finite()
    {
        return Ok(value);
    }
    match Expression::parse(source, &HashMap::new()) {
        Ok(Expression::Literal(value)) if value.is_finite() => Ok(value),
        _ => Err(format!("unsupported number or formula {source:?}")),
    }
}

type Binary = fn(f64, f64) -> f64;

// Rainmeter gives comparisons and logical operators the same precedence, and
// bitwise operators share precedence with exponentiation.
const OPERATORS: &[(&str, u8, Binary)] = &[
    ("**", 5, f64::powf),
    ("&&", 2, |a, b| f64::from(a != 0.0 && b != 0.0)),
    ("||", 2, |a, b| f64::from(a != 0.0 || b != 0.0)),
    ("<>", 2, |a, b| f64::from(a != b)),
    ("<=", 2, |a, b| f64::from(a <= b)),
    (">=", 2, |a, b| f64::from(a >= b)),
    ("<<", 5, |a, b| (a as i64).wrapping_shl(b as u32) as f64),
    (">>", 5, |a, b| (a as i64).wrapping_shr(b as u32) as f64),
    ("=", 2, |a, b| f64::from(a == b)),
    ("<", 2, |a, b| f64::from(a < b)),
    (">", 2, |a, b| f64::from(a > b)),
    ("+", 3, |a, b| a + b),
    ("-", 3, |a, b| a - b),
    ("*", 4, |a, b| a * b),
    ("/", 4, |a, b| a / b),
    ("%", 4, |a, b| a % b),
    ("^", 5, |a, b| (a as i64 ^ b as i64) as f64),
    ("&", 5, |a, b| (a as i64 & b as i64) as f64),
    ("|", 5, |a, b| (a as i64 | b as i64) as f64),
];

struct Parser<'a> {
    random: Option<Rc<RandomNumbers>>,
    input: &'a str,
    measures: &'a HashMap<String, usize>,
    depth: usize,
    nodes: usize,
}

impl Parser<'_> {
    fn take(&mut self, token: &str) -> bool {
        self.input = self.input.trim_start();
        if let Some(tail) = self.input.strip_prefix(token) {
            self.input = tail;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, token: &str) -> Result<(), String> {
        self.take(token)
            .then_some(())
            .ok_or_else(|| format!("expected {token:?} in formula"))
    }

    fn expression(&mut self, precedence: u8) -> Result<Expression, String> {
        self.nodes += 1;
        if self.depth >= 64 || self.nodes > 512 {
            return Err("formula exceeds nesting or size limit".into());
        }
        self.depth += 1;
        let mut left = self.atom()?;
        loop {
            self.input = self.input.trim_start();
            let operator = OPERATORS
                .iter()
                .find(|(token, _, _)| self.input.starts_with(token));
            if let Some(&(token, level, op)) = operator {
                if level <= precedence {
                    break;
                }
                self.input = &self.input[token.len()..];
                left = Expression::binary(op, left, self.expression(level)?);
            } else if precedence == 0 && self.take("?") {
                let yes = self.expression(0)?;
                self.expect(":")?;
                let no = self.expression(0)?;
                left = match left {
                    Expression::Literal(value) if value != 0.0 => yes,
                    Expression::Literal(_) => no,
                    _ => Expression::Conditional(Box::new((left, yes, no))),
                };
            } else {
                break;
            }
        }
        self.depth -= 1;
        Ok(left)
    }

    fn atom(&mut self) -> Result<Expression, String> {
        if self.take("(") {
            let value = self.expression(0)?;
            self.expect(")")?;
            return Ok(value);
        }
        if self.take("-") {
            return Ok(Expression::unary(|n| -n, self.expression(5)?));
        }
        if self.take("+") {
            return self.expression(5);
        }
        if self.take("~") {
            return Ok(Expression::unary(
                |n| (!(n as i64)) as f64,
                self.expression(5)?,
            ));
        }
        if self.take("[") {
            let (name, rest) = self
                .input
                .split_once(']')
                .ok_or("unterminated measure reference")?;
            self.input = rest;
            return self.reference(name, true);
        }
        if self
            .input
            .starts_with(|c: char| c.is_ascii_digit() || c == '.')
        {
            let end = decimal_prefix(self.input);
            let (text, rest) = self.input.split_at(end);
            self.input = rest;
            return text
                .parse::<f64>()
                .map(Expression::Literal)
                .map_err(|_| format!("invalid number {text:?}"));
        }
        let end = self
            .input
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(self.input.len());
        if end == 0 {
            return Err(format!("expected a number or measure at {:?}", self.input));
        }
        let (name, rest) = self.input.split_at(end);
        self.input = rest;
        if self.take("(") {
            let a = self.expression(0)?;
            let lower = name.to_ascii_lowercase();
            if self.take(",") {
                let b = self.expression(0)?;
                self.expect(")")?;
                let op: Binary = match lower.as_str() {
                    "min" => f64::min,
                    "max" => f64::max,
                    "atan2" => f64::atan2,
                    "round" => |a, b| {
                        let scale = 10_f64.powi(b as i32);
                        (a * scale).round() / scale
                    },
                    _ => {
                        return Err(format!(
                            "unsupported two-argument formula function {name:?}"
                        ));
                    }
                };
                return Ok(Expression::binary(op, a, b));
            }
            self.expect(")")?;
            let op: fn(f64) -> f64 = match lower.as_str() {
                "floor" => f64::floor,
                "ceil" => f64::ceil,
                "round" => f64::round,
                "frac" => f64::fract,
                "trunc" => f64::trunc,
                "sqrt" => f64::sqrt,
                "abs" => f64::abs,
                "sin" => f64::sin,
                "cos" => f64::cos,
                "tan" => f64::tan,
                "atan" => f64::atan,
                "acos" => f64::acos,
                "asin" => f64::asin,
                "rad" => f64::to_radians,
                "deg" => f64::to_degrees,
                "ln" => f64::ln,
                "exp" => f64::exp,
                "log" => f64::log10,
                "neg" => |x| -x,
                "sgn" => |x| f64::from(x > 0.0) - f64::from(x < 0.0),
                _ => return Err(format!("unsupported formula function {name:?}")),
            };
            return Ok(Expression::unary(op, a));
        }
        self.reference(name, false)
    }

    fn reference(&self, name: &str, bracketed: bool) -> Result<Expression, String> {
        let key = name.trim().to_ascii_lowercase();
        if !bracketed
            && key == "random"
            && let Some(random) = &self.random
            && (!random.updated || !self.measures.contains_key(&key))
        {
            return Ok(if random.updated {
                Expression::Random(Rc::clone(random))
            } else {
                Expression::Literal(random.next())
            });
        }
        if let Some(&idx) = self.measures.get(&key) {
            return Ok(Expression::Measure(idx, bracketed));
        }
        if !bracketed {
            match key.as_str() {
                "counter" => return Ok(Expression::Counter),
                "pi" => return Ok(Expression::Literal(std::f64::consts::PI)),
                "e" => return Ok(Expression::Literal(std::f64::consts::E)),
                _ => {}
            }
        }
        Err(format!("unknown measure {name:?} in formula"))
    }
}

fn decimal_prefix(input: &str) -> usize {
    let b = input.as_bytes();
    let mut i = 0;
    if matches!(b.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let start = i;
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return start;
        }
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    i
}

pub(super) fn text_number(input: &str) -> f64 {
    let text = input.trim_start();
    text[..decimal_prefix(text)].parse().unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_respects_bounds_and_unique_cycles_inside_formulas() {
        let mut options = super::super::Options::from([
            ("lowbound".into(), "7".into()),
            ("highbound".into(), "9".into()),
            ("uniquerandom".into(), "1".into()),
            ("updaterandom".into(), "1".into()),
        ]);
        let expr = Expression::calc("1 + Random", &HashMap::new(), &options).unwrap();
        for _ in 0..2 {
            let mut values = (0..3)
                .map(|_| expr.value(0., &|_, _| 0.) as i32)
                .collect::<Vec<_>>();
            values.sort_unstable();
            assert_eq!(values, [8, 9, 10]);
        }
        options.remove("updaterandom");
        let fixed = Expression::calc("Random", &HashMap::new(), &options).unwrap();
        assert_eq!(fixed.value(1., &|_, _| 0.), fixed.value(2., &|_, _| 0.));
    }

    #[test]
    fn computes_position_and_size_types() {
        assert_eq!(number("((1920-(40*1.25))-(0*2))").unwrap(), 1870.0);
        assert_eq!(number("(20.8*1.25)").unwrap(), 26.0);
        assert_eq!(number("-1*0+1").unwrap(), 1.0);
        assert_eq!(number("(3**3) ^ 1").unwrap(), 26.0);
        assert!(number("3 +").is_err());
    }

    #[test]
    fn expressions_follow_rainmeter_precedence_and_reject_unknown_references() {
        let names = HashMap::from([("hour".to_owned(), 0)]);
        let expr = Expression::parse(
            "(Hour>3) && ([Hour]<12) ? 1111 : (Hour<18 ? 2222 : 3333)",
            &names,
        )
        .unwrap();
        for (hour, expected) in [(5., 1111.), (14., 2222.), (20., 3333.)] {
            assert_eq!(expr.value(0., &|_, _| hour), expected);
        }
        assert!(Expression::parse("missing+1", &names).is_err());
        assert_eq!(number("ROUND(16*FRAC(SQRT(6.25)))%16").unwrap(), 8.);
        assert_eq!(number("2**3**2").unwrap(), 64.);
    }
}
