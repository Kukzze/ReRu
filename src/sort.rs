// SPDX-License-Identifier: AGPL-3.0-only
//! `SORT` and `SORT_RO` for lists, sets and sorted sets.
use crate::stream_groups::cstr_eq;
use crate::{
    execute_checked, mark_modified, protocol, remove_expired, run_checked, ClientWatches, Entry,
    Store, Value,
};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Command {
    Sort,
    SortRo,
}

fn parse(name: &[u8]) -> Option<Command> {
    if name.eq_ignore_ascii_case(b"SORT") {
        Some(Command::Sort)
    } else if name.eq_ignore_ascii_case(b"SORT_RO") {
        Some(Command::SortRo)
    } else {
        None
    }
}

pub fn valid_arity(command: &[Vec<u8>]) -> Option<bool> {
    parse(&command[0]).map(|_| command.len() >= 2)
}

/// Redis flags SORT as a write even without STORE, so a replica refuses it.
/// SORT_RO is the form that runs there.
pub fn is_mutating(command: &[Vec<u8>]) -> bool {
    parse(&command[0]) == Some(Command::Sort)
}

/// Where the STORE key is, for Cluster routing and access tracking. Operands
/// are skipped, so a value that spells STORE is not taken for the option.
pub(crate) fn store_key_index(command: &[Vec<u8>]) -> Option<usize> {
    if !is_mutating(command) {
        return None;
    }
    let mut destination = None;
    let mut at = 2;
    while let Some(argument) = command.get(at) {
        if cstr_eq(argument, b"STORE") {
            destination = Some(at + 1);
            at += 2;
        } else if cstr_eq(argument, b"BY") || cstr_eq(argument, b"GET") {
            at += 2;
        } else if cstr_eq(argument, b"LIMIT") {
            at += 3;
        } else {
            at += 1;
        }
    }
    destination.filter(|index| *index < command.len())
}

fn wrong_type() -> Vec<u8> {
    b"-WRONGTYPE Operation against a key holding the wrong kind of value\r\n".to_vec()
}

#[derive(Default)]
struct Options<'a> {
    alpha: bool,
    descending: bool,
    limit: Option<(i64, i64)>,
    destination: Option<&'a [u8]>,
}

impl Options<'_> {
    /// The part of the sorted order to keep. A negative offset starts at the
    /// first element and a negative count means "all", both matching Redis.
    fn window(&self, len: usize) -> Range<usize> {
        let (offset, count) = self.limit.unwrap_or((0, -1));
        let start = usize::try_from(offset.max(0)).unwrap_or(len).min(len);
        let count = usize::try_from(count).unwrap_or(len);
        start..start.saturating_add(count).min(len)
    }
}

fn parse_integer(bytes: &[u8]) -> Result<i64, Vec<u8>> {
    protocol::parse_int(bytes)
        .ok_or_else(|| protocol::error("value is not an integer or out of range"))
}

/// Read the options from left to right: the first bad one is the error, and
/// the last of a repeated one counts.
fn parse_options(kind: Command, mut arguments: &[Vec<u8>]) -> Result<Options<'_>, Vec<u8>> {
    let mut options = Options::default();
    while let Some((option, rest)) = arguments.split_first() {
        arguments = if cstr_eq(option, b"ASC") {
            options.descending = false;
            rest
        } else if cstr_eq(option, b"DESC") {
            options.descending = true;
            rest
        } else if cstr_eq(option, b"ALPHA") {
            options.alpha = true;
            rest
        } else {
            match rest {
                [offset, count, rest @ ..] if cstr_eq(option, b"LIMIT") => {
                    options.limit = Some((parse_integer(offset)?, parse_integer(count)?));
                    rest
                }
                [destination, rest @ ..] if cstr_eq(option, b"STORE") && kind == Command::Sort => {
                    options.destination = Some(destination);
                    rest
                }
                [_, ..] if cstr_eq(option, b"BY") => {
                    return Err(protocol::error("SORT BY is not supported by ReRu"))
                }
                [_, ..] if cstr_eq(option, b"GET") => {
                    return Err(protocol::error("SORT GET is not supported by ReRu"))
                }
                _ => return Err(protocol::error("syntax error")),
            }
        };
    }
    Ok(options)
}

/// A number the way Redis reads it for SORT: decimal, hexadecimal or an
/// infinity, with an optional sign and nothing around it.
fn parse_number(bytes: &[u8]) -> Option<f64> {
    let text = std::str::from_utf8(bytes).ok()?;
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let hexadecimal = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"));
    let number = if let Some(digits) = hexadecimal {
        let magnitude = parse_hexadecimal(digits)?;
        if text.starts_with('-') {
            -magnitude
        } else {
            magnitude
        }
    } else {
        let number = text.parse::<f64>().ok().filter(|number| !number.is_nan())?;
        let at_limit = number == 0.0 || number.is_infinite();
        if at_limit && !accepted_at_limit(unsigned) {
            return None;
        }
        number
    };
    // -0 equals 0, and like any other tie their bytes decide.
    Some(if number == 0.0 { 0.0 } else { number })
}

/// Rust reads a decimal that an f64 cannot hold as zero or infinity. Redis
/// refuses it, unless it is at most 19 digits times a power of ten from -342
/// to 308: `1e309` is an error there and `9e308` is infinity.
fn accepted_at_limit(text: &str) -> bool {
    let (digits, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let fraction = digits.split_once('.').map_or(0, |(_, digits)| digits.len());
    let significant = digits
        .bytes()
        .filter(u8::is_ascii_digit)
        .skip_while(|digit| *digit == b'0')
        .count();
    // Without a digit from 1 to 9 this is a plain zero or "inf".
    significant == 0
        || significant <= 19
            && exponent.parse::<i64>().is_ok_and(|exponent| {
                (-342..=308).contains(&exponent.saturating_sub(fraction as i64))
            })
}

/// Hexadecimal digits such as `1.8p3`, which Rust has no parser for. Redis
/// refuses every value here that an f64 cannot hold.
fn parse_hexadecimal(text: &str) -> Option<f64> {
    let (digits, exponent) = match text.split_once(['p', 'P']) {
        Some((digits, exponent)) => (digits, exponent.parse::<i64>().ok()?),
        None => (text, 0),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut significand = 0u64;
    let mut power = exponent.checked_sub(4 * fraction.len() as i64)?;
    for digit in whole.chars().chain(fraction.chars()) {
        let digit = u64::from(digit.to_digit(16)?);
        if significand >> 60 == 0 {
            significand = (significand << 4) | digit;
        } else {
            // Past 64 bits a digit can only decide which way to round.
            significand |= u64::from(digit != 0);
            power = power.checked_add(4)?;
        }
    }
    if significand == 0 {
        return Some(0.0);
    }
    // Two factors, because 2^power alone may be outside the range of an f64.
    let power = power.clamp(-2000, 2000) as i32;
    let half = power / 2;
    let number = significand as f64 * 2f64.powi(half) * 2f64.powi(power - half);
    (number != 0.0 && number.is_finite()).then_some(number)
}

/// The elements of a key, and whether it is a list: only a list has an order
/// of its own.
struct Elements {
    values: Vec<Vec<u8>>,
    is_list: bool,
}

fn copy_elements(key: &[u8], store: &Store) -> Result<Elements, Vec<u8>> {
    let mut entries = store.entries.lock().unwrap();
    remove_expired(&mut entries, key);
    let mut is_list = false;
    let values = match entries.get(key).map(|entry| &entry.value) {
        Some(Value::List(items)) => {
            is_list = true;
            items.iter().cloned().collect()
        }
        Some(Value::Set(members)) => members.iter().cloned().collect(),
        Some(Value::SortedSet(members)) => members
            .entries()
            .map(|(member, _)| member.clone())
            .collect(),
        Some(_) => return Err(wrong_type()),
        None => Vec::new(),
    };
    Ok(Elements { values, is_list })
}

struct Item {
    number: f64,
    /// How many leading bytes of the value are compared.
    compared: usize,
    position: usize,
    value: Vec<u8>,
}

fn sort(elements: Elements, options: &Options<'_>) -> Result<Vec<Vec<u8>>, Vec<u8>> {
    // Without STORE, Redis compares ALPHA strings as C strings: a NUL ends the
    // comparison and ties stay in the order of the list. In a set or sorted
    // set they have no fixed order there, so here all their bytes count, as
    // they do in Redis with STORE.
    let c_strings = options.alpha && options.destination.is_none() && elements.is_list;
    let mut items = Vec::with_capacity(elements.values.len());
    for (position, value) in elements.values.into_iter().enumerate() {
        let number = if options.alpha {
            0.0
        } else {
            parse_number(&value).ok_or_else(|| {
                protocol::error("One or more scores can't be converted into double")
            })?
        };
        let nul = if c_strings {
            value.iter().position(|byte| *byte == 0)
        } else {
            None
        };
        items.push(Item {
            number,
            compared: nul.unwrap_or(value.len()),
            position,
            value,
        });
    }
    let compare = |left: &Item, right: &Item| {
        let (left_bytes, right_bytes) =
            (&left.value[..left.compared], &right.value[..right.compared]);
        let order = left
            .number
            .total_cmp(&right.number)
            .then_with(|| left_bytes.cmp(right_bytes));
        let order = if options.descending {
            order.reverse()
        } else {
            order
        };
        order.then(left.position.cmp(&right.position))
    };
    let window = options.window(items.len());
    if window.is_empty() {
        return Ok(Vec::new());
    }
    // Split off what LIMIT leaves out before sorting, so that a few elements
    // of a large key stay cheap.
    if window.end < items.len() {
        items.select_nth_unstable_by(window.end, compare);
        items.truncate(window.end);
    }
    if window.start > 0 {
        items.select_nth_unstable_by(window.start, compare);
        items.drain(..window.start);
    }
    items.sort_unstable_by(compare);
    Ok(items.into_iter().map(|item| item.value).collect())
}

fn store_list(destination: &[u8], list: Vec<Vec<u8>>, store: &Store) -> Vec<u8> {
    let count = list.len();
    let mut entries = store.entries.lock().unwrap();
    remove_expired(&mut entries, destination);
    if count == 0 {
        if entries.remove(destination).is_some() {
            mark_modified(store, destination);
        }
    } else {
        entries.insert(
            destination.to_vec(),
            Entry {
                value: Value::List(list.into()),
                expires_at: None,
            },
        );
        mark_modified(store, destination);
    }
    format!(":{count}\r\n").into_bytes()
}

fn run(kind: Command, command: &[Vec<u8>], store: &Store) -> Result<Vec<u8>, Vec<u8>> {
    let options = parse_options(kind, &command[2..])?;
    let list = sort(copy_elements(&command[1], store)?, &options)?;
    Ok(match options.destination {
        Some(destination) => store_list(destination, list, store),
        None => protocol::array(&list),
    })
}

/// The whole command in one go, for a caller that holds command_gate.
pub fn execute(command: &[Vec<u8>], store: &Store) -> Option<Vec<u8>> {
    let kind = parse(&command[0])?;
    if valid_arity(command) == Some(false) {
        return Some(protocol::error(&format!(
            "wrong number of arguments for '{}' command",
            String::from_utf8_lossy(&command[0]).to_ascii_lowercase()
        )));
    }
    Some(run(kind, command, store).unwrap_or_else(|error| error))
}

/// A SORT with its elements already in order. See `prepare`.
pub struct Prepared<'a> {
    /// Time spent on it so far, without the wait for command_gate.
    pub elapsed: Duration,
    outcome: Outcome<'a>,
}

enum Outcome<'a> {
    Reply(Vec<u8>),
    Store {
        destination: &'a [u8],
        list: Vec<Vec<u8>>,
        source: ClientWatches,
    },
}

/// Do the slow part of a SORT before its turn under command_gate: take the
/// gate only to copy the elements, and sort them while other clients go on.
/// `None` leaves the command to `execute`, which also reports the errors.
pub fn prepare<'a>(command: &'a [Vec<u8>], store: &Store) -> Option<Prepared<'a>> {
    let kind = parse(&command[0])?;
    let options = parse_options(kind, command.get(2..)?).ok()?;
    let mut source = ClientWatches::new(Arc::clone(store));
    let gate = store.command_gate.lock().unwrap();
    let started = Instant::now();
    store.eviction.touch(command, store);
    if options.destination.is_some() {
        source.watch(&command[1..2]);
    }
    let elements = copy_elements(&command[1], store).ok()?;
    drop(gate);
    let outcome = match (sort(elements, &options), options.destination) {
        (Ok(list), Some(destination)) => Outcome::Store {
            destination,
            list,
            source,
        },
        (Ok(list), None) => Outcome::Reply(protocol::array(&list)),
        (Err(error), _) => Outcome::Reply(error),
    };
    Some(Prepared {
        elapsed: started.elapsed(),
        outcome,
    })
}

impl Prepared<'_> {
    /// The caller holds command_gate.
    pub fn finish(self, command: &[Vec<u8>], store: &Store) -> Vec<u8> {
        match self.outcome {
            Outcome::Reply(reply) => reply,
            // The source was written in the meantime. Storing the older order
            // after that write would not look atomic, so sort again, this time
            // with the gate held.
            Outcome::Store { source, .. } if source.changed() => {
                execute_checked(command, store, true)
            }
            Outcome::Store {
                destination, list, ..
            } => run_checked(command, store, || store_list(destination, list, store)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_have_the_value_redis_gives_them() {
        for (text, expected) in [
            ("-12.5e1", -125.0),
            ("-0", 0.0),
            ("0x10", 16.0),
            ("-0X1.8p+3", -12.0),
            ("0x.8p-1", 0.25),
            ("0x1p-1074", f64::from_bits(1)),
            ("0x1.fffffffffffffp1023", f64::MAX),
            // Halfway goes to the even neighbour, and any later digit tips it.
            ("0x1.00000000000008p0", 1.0),
            ("0x1.000000000000080000001p0", 1.0 + f64::EPSILON),
            ("9e308", f64::INFINITY),
            ("-1e-342", 0.0),
            ("0e99999999999999999999", 0.0),
        ] {
            let number = parse_number(text.as_bytes());
            assert_eq!(number.map(f64::to_bits), Some(expected.to_bits()), "{text}");
        }
        for text in [
            "+-5",
            "0x-1",
            "0x1p1024",
            "0x1.fffffffffffff8p1023",
            "0x1p-1075",
            "0x1p99999999999999999999",
            "1e309",
            "1e-343",
            "1e99999999999999999999",
            "0.1e-9223372036854775808",
            "0x.1p-9223372036854775808",
            // With 20 digits only the value counts, and this one is too large.
            "18446744073709551616e289",
        ] {
            assert_eq!(parse_number(text.as_bytes()), None, "{text}");
        }
    }
}
