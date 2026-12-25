//! @layer L3
//! @purpose Normalize persisted auth deadlines and signed claim times to Unix seconds.
//! @invariants UTC only. Truncate fractional seconds so a deadline is never extended.
//! @public-surface Internal to gateway authentication.

const MAX_SECONDS: i64 = 253_402_300_799; // 9999-12-31T23:59:59Z

pub(crate) fn claim_expiry(iat: i64, exp: i64) -> Option<i64> {
    // Original tickets and current tickets both use v1, but the former use milliseconds.
    if iat < 0 || exp < iat {
        return None;
    }
    if exp <= MAX_SECONDS {
        return Some(exp);
    }
    (iat > MAX_SECONDS && exp / 1000 <= MAX_SECONDS).then_some(exp / 1000)
}

pub(crate) fn db_expiry(raw: &str) -> Option<i64> {
    if raw.len() <= 12 && raw.bytes().all(|b| b.is_ascii_digit()) {
        return raw.parse::<i64>().ok().filter(|&n| n <= MAX_SECONDS);
    }
    let utc = raw
        .strip_suffix('Z')
        .or_else(|| raw.strip_suffix("+00:00"))?;
    let whole = if let Some((whole, fraction)) = utc.split_once('.') {
        if !(1..=9).contains(&fraction.len()) || !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        whole
    } else {
        utc
    };
    let (date, time) = whole.split_once('T')?;
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let (hour, rest) = time.split_once(':')?;
    let (minute, second) = rest.split_once(':')?;
    let number = |digits: &str, len: usize| {
        if digits.len() != len || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse::<i64>().ok()
    };
    let year = number(year, 4)?;
    let month = number(month, 2)?;
    let day = number(day, 2)?;
    let hour = number(hour, 2)?;
    let minute = number(minute, 2)?;
    let second = number(second, 2)?;
    if year < 1970 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let february = if leap { 29 } else { 28 };
    let months = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let index = usize::try_from(month - 1).ok()?;
    if !(1..=months[index]).contains(&day) {
        return None;
    }
    let leaps = |y: i64| y / 4 - y / 100 + y / 400;
    let days = (year - 1970) * 365 + leaps(year - 1) - leaps(1969)
        + months[..index].iter().sum::<i64>()
        + day
        - 1;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}
