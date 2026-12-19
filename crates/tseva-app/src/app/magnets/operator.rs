//! The operator's side of the booth: a PIN that locks the settings, and the keys of the
//! event screen, which can be remapped (saved in the preferences, with a conflict check).

use std::collections::HashMap;

use eframe::egui::Key;

/// 4 to 6 digits.
pub fn valid_pin(pin: &str) -> bool {
    (4..=6).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

fn hash_pin(salt: &str, pin: &str) -> blake3::Hash {
    blake3::hash(format!("tseva-pin:{salt}:{pin}").as_bytes())
}

fn new_salt() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(super::project::unix_ms());
    format!("{:016x}", h.finish())
}

/// What is stored for a PIN: a random salt and the hash, never the PIN itself.
pub fn make_pin(pin: &str) -> Option<String> {
    valid_pin(pin).then(|| {
        let salt = new_salt();
        format!("{salt}${}", hash_pin(&salt, pin).to_hex())
    })
}

pub fn check_pin(stored: &str, pin: &str) -> bool {
    let Some((salt, hash)) = stored.split_once('$') else { return false };
    blake3::Hash::from_hex(hash).is_ok_and(|h| h == hash_pin(salt, pin))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Approve,
    Skip,
    Print,
    Newest,
    Prev,
    Next,
    AutoExp,
    Orient,
}

/// Action, id in the preferences, name on screen, default key.
pub const ACTS: [(Act, &str, &str, Key); 8] = [
    (Act::Approve, "approve", "Add to queue", Key::Space),
    (Act::Skip, "skip", "Skip", Key::X),
    (Act::Print, "print", "Print now", Key::P),
    (Act::Newest, "newest", "Newest photo", Key::N),
    (Act::Prev, "prev", "Previous", Key::ArrowLeft),
    (Act::Next, "next", "Next", Key::ArrowRight),
    (Act::AutoExp, "autoexp", "Auto exposure", Key::A),
    (Act::Orient, "orient", "Turn the photo", Key::O),
];

pub fn key_for(map: &HashMap<String, String>, act: Act) -> Key {
    let (_, id, _, default) = ACTS.iter().find(|a| a.0 == act).copied().unwrap_or(ACTS[0]);
    map.get(id).and_then(|n| Key::from_name(n)).unwrap_or(default)
}

fn is_digit_key(k: Key) -> bool {
    matches!(k, Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 | Key::Num6 | Key::Num7 | Key::Num8 | Key::Num9)
}

/// Gives `act` a new key. The key must be free (the digits stay for the copies).
pub fn set_key(map: &mut HashMap<String, String>, act: Act, key: Key) -> Result<(), String> {
    if is_digit_key(key) {
        return Err("The number keys are for the copies".into());
    }
    if let Some(other) = ACTS.iter().find(|a| a.0 != act && key_for(map, a.0) == key) {
        return Err(format!("{} already uses {}", other.2, key.name()));
    }
    let id = ACTS.iter().find(|a| a.0 == act).map_or("", |a| a.1);
    map.insert(id.to_string(), key.name().to_string());
    Ok(())
}

pub fn reset_keys(map: &mut HashMap<String, String>) {
    map.retain(|k, _| !ACTS.iter().any(|a| a.1 == k));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pin_is_checked_against_a_salted_hash() {
        let stored = make_pin("4821").unwrap();
        assert!(!stored.contains("4821"));
        assert!(check_pin(&stored, "4821"));
        assert!(!check_pin(&stored, "4822"));
        assert!(!check_pin(&stored, ""));
        assert!(!check_pin("garbage", "4821"));
        assert!(make_pin("12").is_none() && make_pin("12a45").is_none() && make_pin("1234567").is_none());
        assert!(valid_pin("123456"));
    }

    #[test]
    fn keys_can_be_remapped_but_not_doubled() {
        let mut m = HashMap::new();
        assert_eq!(key_for(&m, Act::Print), Key::P);
        assert!(set_key(&mut m, Act::Print, Key::Enter).is_ok());
        assert_eq!(key_for(&m, Act::Print), Key::Enter);
        // X is the skip key.
        assert!(set_key(&mut m, Act::Orient, Key::X).is_err());
        assert!(set_key(&mut m, Act::Orient, Key::Num3).is_err());
        // P is free again.
        assert!(set_key(&mut m, Act::Orient, Key::P).is_ok());
        reset_keys(&mut m);
        assert_eq!(key_for(&m, Act::Print), Key::P);
    }
}
