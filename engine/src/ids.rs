//! Identifier formats of the UAE. All identifiers in the demo are made up, but each has the right shape and
//! check digit, so that the validation is real.

/// A UAE IBAN: "AE", 2 check digits, a 3-digit bank code and a 16-digit account number, 23 characters.
pub fn iban_valid(iban: &str) -> bool {
    let iban: String = iban.chars().filter(|c| !c.is_whitespace()).collect();
    iban.len() == 23 && iban.starts_with("AE") && iban[2..].bytes().all(|b| b.is_ascii_digit()) && mod97(&iban) == 1
}

/// The IBAN for a bank code and an account number, with its check digits.
pub fn iban_ae(bank: &str, account: &str) -> Option<String> {
    if bank.len() != 3 || account.len() != 16 || !bank.bytes().chain(account.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let check = 98 - mod97(&format!("AE00{bank}{account}"));
    Some(format!("AE{check:02}{bank}{account}"))
}

/// ISO 13616: the first four characters go to the end, letters become 10 to 35, and the number is divided by 97.
fn mod97(iban: &str) -> u32 {
    let rearranged = iban[4..].chars().chain(iban[..4].chars());
    let mut rest = 0u32;
    for c in rearranged {
        let value = match c {
            '0'..='9' => c as u32 - '0' as u32,
            'A'..='Z' => c as u32 - 'A' as u32 + 10,
            _ => return 0,
        };
        rest = if value >= 10 { (rest * 100 + value) % 97 } else { (rest * 10 + value) % 97 };
    }
    rest
}

/// Emirates ID: "784-YYYY-NNNNNNN-C", 784 for the UAE, a year, seven digits and a Luhn check digit.
pub fn emirates_id_valid(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    if parts.len() != 4 || parts[0] != "784" || parts[1].len() != 4 || parts[2].len() != 7 || parts[3].len() != 1 {
        return false;
    }
    let digits: String = parts.concat();
    digits.bytes().all(|b| b.is_ascii_digit()) && luhn(&digits[..14]) == digits.as_bytes()[14] - b'0'
}

pub fn emirates_id(year: u16, number: u32) -> String {
    let body = format!("784{year:04}{:07}", number % 10_000_000);
    format!("784-{year:04}-{:07}-{}", number % 10_000_000, luhn(&body))
}

/// The digit that makes the Luhn sum of `digits` + itself divisible by 10.
fn luhn(digits: &str) -> u8 {
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            if i % 2 == 0 {
                let twice = d * 2;
                if twice > 9 { twice - 9 } else { twice }
            } else {
                d
            }
        })
        .sum();
    ((10 - sum % 10) % 10) as u8
}

fn digits(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_digit())
}

/// MOHRE person ID (on the labour card): 14 digits. It identifies the employee in the WPS file.
pub fn person_id_valid(s: &str) -> bool {
    digits(s, 14)
}

/// Routing code of a bank or exchange house in the WPS: 9 digits.
pub fn routing_code_valid(s: &str) -> bool {
    digits(s, 9)
}

/// MOHRE establishment number, written with 13 digits in the WPS file.
pub fn establishment_id_valid(s: &str) -> bool {
    digits(s, 13)
}

/// A UAE mobile number: +971 5X XXX XXXX.
pub fn mobile_valid(s: &str) -> bool {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    s.len() == 13 && s.starts_with("+9715") && s[1..].bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ibans_are_checked_with_mod_97() {
        // The example IBAN that UAE banks publish.
        assert!(iban_valid("AE070331234567890123456"));
        assert!(iban_valid("AE07 0331 2345 6789 0123 456"));
        assert!(!iban_valid("AE080331234567890123456"));
        assert!(!iban_valid("AE07033123456789012345"));
        let made = iban_ae("071", "0000012345678901").unwrap();
        assert!(iban_valid(&made), "{made}");
        assert_eq!(made.len(), 23);
        assert!(iban_ae("71", "0000012345678901").is_none());
    }

    #[test]
    fn a_wrong_digit_anywhere_breaks_the_iban() {
        let iban = iban_ae("072", "1234567890123456").unwrap();
        for i in 4..iban.len() {
            let mut b = iban.clone().into_bytes();
            b[i] = if b[i] == b'9' { b'0' } else { b[i] + 1 };
            assert!(!iban_valid(std::str::from_utf8(&b).unwrap()), "{i}");
        }
    }

    #[test]
    fn emirates_ids_have_a_luhn_digit() {
        let id = emirates_id(1990, 1234567);
        assert!(emirates_id_valid(&id), "{id}");
        let mut wrong = id.clone();
        let last = wrong.pop().unwrap();
        wrong.push(if last == '9' { '0' } else { char::from(last as u8 + 1) });
        assert!(!emirates_id_valid(&wrong));
        assert!(!emirates_id_valid("785-1990-1234567-1"));
    }

    #[test]
    fn other_formats() {
        assert!(person_id_valid("10024587654321"));
        assert!(!person_id_valid("1002458765432"));
        assert!(routing_code_valid("807102301"));
        assert!(establishment_id_valid("0000001234567"));
        assert!(mobile_valid("+971 50 123 4567"));
        assert!(!mobile_valid("+971 40 123 4567"));
    }
}
