pub(super) fn number(source: &str) -> Result<f64, String> {
    if let Ok(value) = source.parse::<f64>()
        && value.is_finite()
    {
        return Ok(value);
    }
    let unsupported = || format!("unsupported number or formula {source:?}");
    let mut input = source.as_bytes();
    let value = expression(&mut input, 0).ok_or_else(unsupported)?;
    if !trim(input).is_empty() || !value.is_finite() {
        return Err(unsupported());
    }
    Ok(value)
}

fn expression(input: &mut &[u8], priority: u8) -> Option<f64> {
    let mut value = match take(input) {
        Some(b'(') => {
            let value = expression(input, 0)?;
            (take(input) == Some(b')')).then_some(value)?
        }
        Some(b'+') => expression(input, 3)?,
        Some(b'-') => -expression(input, 3)?,
        Some(byte) if byte.is_ascii_digit() || byte == b'.' => {
            let mut number = vec![byte];
            while let Some(&next) = input
                .first()
                .filter(|next| next.is_ascii_digit() || **next == b'.')
            {
                number.push(next);
                *input = &input[1..];
            }
            std::str::from_utf8(&number).ok()?.parse().ok()?
        }
        _ => return None,
    };
    loop {
        let Some(&operator) = trim(input).first() else {
            return Some(value);
        };
        let level = match operator {
            b'+' | b'-' => 1,
            b'*' | b'/' | b'%' => 2,
            b'^' => 3,
            _ => return Some(value),
        };
        if level <= priority {
            return Some(value);
        }
        take(input);
        let right = expression(input, level - u8::from(operator == b'^'))?;
        value = match operator {
            b'+' => value + right,
            b'-' => value - right,
            b'*' => value * right,
            b'/' => value / right,
            b'%' => value % right,
            b'^' => value.powf(right),
            _ => unreachable!(),
        };
    }
}

fn take(input: &mut &[u8]) -> Option<u8> {
    let (first, remaining) = trim(input).split_first()?;
    *input = remaining;
    Some(*first)
}

fn trim(input: &[u8]) -> &[u8] {
    let whitespace = input
        .iter()
        .take_while(|byte| byte.is_ascii_whitespace())
        .count();
    &input[whitespace..]
}

#[cfg(test)]
mod tests {
    use super::number;

    #[test]
    fn computes_position_and_size_types() {
        assert_eq!(number("((1920-(40*1.25))-(0*2))").unwrap(), 1870.0);
        assert_eq!(number("(20.8*1.25)").unwrap(), 26.0);
        assert_eq!(number("-1*0+1").unwrap(), 1.0);
        assert!(number("3 +").is_err());
    }
}
