//! Passwords that let a program use the clipboard without asking again.
//!
//! Port of `kitty/clipboard_grants.zig` at `vt-1.1.0`.

use super::MAX_PASSWORD_LEN;
use crate::random::EntropyUnavailable;

const MAX_ENTRIES: usize = 32;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Direction {
    Read,
    Write,
}

/// The passwords granted so far. It has no `Debug`, because they are secret.
#[derive(Default)]
pub(crate) struct Grants(Vec<Entry>);

struct Entry {
    password: String,
    read: bool,
    write: bool,
    one_time: bool,
}

impl Grants {
    /// Allow a password in one direction, besides what it already allows.
    pub(crate) fn grant(&mut self, password: &str, direction: Direction, one_time: bool) {
        if password.is_empty() || password.len() > MAX_PASSWORD_LEN {
            return;
        }
        let index = self.find(password).unwrap_or_else(|| {
            if self.0.len() >= MAX_ENTRIES {
                self.0.remove(0);
            }
            self.0.push(Entry {
                password: password.to_owned(),
                read: false,
                write: false,
                one_time,
            });
            self.0.len() - 1
        });
        let entry = &mut self.0[index];
        entry.one_time &= one_time;
        match direction {
            Direction::Read => entry.read = true,
            Direction::Write => entry.write = true,
        }
    }

    /// Whether a password allows this direction. Like Kitty, this uses up a
    /// one-time password even if it allows only the other direction.
    pub(crate) fn check(&mut self, password: &str, direction: Direction) -> bool {
        let Some(index) = self.find(password) else {
            return false;
        };
        let entry = &self.0[index];
        let allowed = match direction {
            Direction::Read => entry.read,
            Direction::Write => entry.write,
        };
        if entry.one_time {
            self.0.swap_remove(index);
        }
        allowed
    }

    fn find(&self, password: &str) -> Option<usize> {
        self.0.iter().position(|entry| entry.password == password)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

/// Kitty's alphabet: letters and digits without the ones that look alike.
const ONE_TIME_ALPHABET: &[u8] = b"23456789abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ";
pub(crate) const ONE_TIME_LEN: usize = 22;

/// Make a password for one paste event. A program that knows it can read the
/// clipboard without asking, so it has to come from secure random bytes.
pub(crate) fn one_time_password(
    fill: impl Fn(&mut [u8]) -> Result<(), EntropyUnavailable>,
) -> Result<String, EntropyUnavailable> {
    // Bytes past the last whole multiple of the alphabet would favor its start.
    let limit = 256 / ONE_TIME_ALPHABET.len() * ONE_TIME_ALPHABET.len();
    let mut password = String::with_capacity(ONE_TIME_LEN);
    while password.len() < ONE_TIME_LEN {
        let mut raw = [0; 2 * ONE_TIME_LEN];
        fill(&mut raw)?;
        password.extend(
            raw.iter()
                .map(|&byte| usize::from(byte))
                .filter(|&byte| byte < limit)
                .take(ONE_TIME_LEN - password.len())
                .map(|byte| char::from(ONE_TIME_ALPHABET[byte % ONE_TIME_ALPHABET.len()])),
        );
    }
    Ok(password)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::Direction::{Read, Write};
    use super::*;

    // Zig: "grants: basic grant and use", "grants: directions are independent".
    #[test]
    fn grants_last_and_are_per_direction() {
        let mut grants = Grants::default();
        assert!(!grants.check("pw", Read));
        grants.grant("pw", Read, false);
        assert!(grants.check("pw", Read));
        assert!(grants.check("pw", Read));
        assert!(!grants.check("pw", Write));
        grants.grant("pw", Write, false);
        assert!(grants.check("pw", Read) && grants.check("pw", Write));
    }

    // Zig: "grants: one-time consumed on check", "grants: one-time consumed
    // even on direction mismatch".
    #[test]
    fn one_time_grants_are_used_up() {
        let mut grants = Grants::default();
        grants.grant("otp", Read, true);
        assert!(grants.check("otp", Read));
        assert!(!grants.check("otp", Read));
        grants.grant("otp", Read, true);
        assert!(!grants.check("otp", Write));
        assert!(!grants.check("otp", Read));
        // A lasting grant for the same password wins.
        grants.grant("otp", Read, true);
        grants.grant("otp", Write, false);
        assert!(grants.check("otp", Read) && grants.check("otp", Read));
    }

    // Zig: "grants: capacity evicts the oldest".
    #[test]
    fn oldest_grant_is_dropped_when_full() {
        let mut grants = Grants::default();
        for i in 0..=MAX_ENTRIES {
            grants.grant(&format!("pw{i}"), Read, false);
        }
        assert_eq!(grants.len(), MAX_ENTRIES);
        assert!(!grants.check("pw0", Read));
        assert!(grants.check(&format!("pw{MAX_ENTRIES}"), Read));
    }

    #[test]
    fn unusable_passwords_are_not_granted() {
        let mut grants = Grants::default();
        grants.grant("", Read, false);
        grants.grant(&"p".repeat(MAX_PASSWORD_LEN + 1), Read, false);
        assert_eq!(grants.len(), 0);
    }

    // Zig: "generateOtp: length and alphabet with a real Io".
    #[test]
    fn one_time_passwords_are_fresh() {
        let make = || one_time_password(crate::random::fill).unwrap();
        let password = make();
        assert_eq!(password.len(), ONE_TIME_LEN);
        assert!(password.bytes().all(|c| ONE_TIME_ALPHABET.contains(&c)));
        assert_ne!(password, make());
    }

    // Zig: "generateOtp: no entropy is an error, never a weak password",
    // "generateOtp: sys override supplies entropy without an Io source".
    #[test]
    fn one_time_passwords_depend_on_the_source() {
        assert_eq!(
            one_time_password(|_| Err(EntropyUnavailable)),
            Err(EntropyUnavailable)
        );
        // Bytes that would favor part of the alphabet are skipped.
        let calls = Cell::new(0);
        let password = one_time_password(|raw| {
            calls.set(calls.get() + 1);
            raw.fill(if calls.get() == 1 { 255 } else { 1 });
            Ok(())
        });
        assert_eq!(password.unwrap(), "3".repeat(ONE_TIME_LEN));
        assert_eq!(calls.get(), 2);
    }
}
