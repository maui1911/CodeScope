//! A phone's passkey: what its browser hands over when it makes one, and each signature after
//! that. The part of WebAuthn Level 2 (§7.1, §7.2) a page needs that knows its one name and asks
//! for one kind of key, ES256, which every phone makes. See `docs/bots/phone.md` §4.
//!
//! No attestation is asked for, so nothing vouches for the passkey but the pairing code it comes
//! with. A check here says why it fails in words for the log and the page.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64;
use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The person touched the phone.
const PRESENT: u8 = 0x01;
/// The phone checked who: the fingerprint, the face or the screen lock.
const VERIFIED: u8 = 0x04;
/// A new key follows.
const HOLDS_KEY: u8 = 0x40;

/// An ES256 key as an authenticator writes it (RFC 9052, in CTAP2's one order of the fields),
/// around its two coordinates of 32 bytes.
const KEY_START: [u8; 10] = [0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
const KEY_MIDDLE: [u8; 3] = [0x22, 0x58, 0x20];

/// The page a passkey is for.
#[derive(Debug, Clone, Copy)]
pub struct Site<'a> {
    /// `https://bots.example.ts.net:8443`.
    pub origin: &'a str,
    /// Its name alone, which a passkey is bound to.
    pub name: &'a str,
}

/// A passkey as the host keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passkey {
    /// The credential's ID, in base64url.
    pub id: String,
    /// The public key: a P-256 point, uncompressed.
    pub key: Vec<u8>,
    /// How often it signed, as it last said; 0 for one that does not count.
    pub count: u32,
}

/// What `navigator.credentials.create` gave; each in base64url.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Made {
    /// The credential's ID.
    pub id: String,
    /// `response.clientDataJSON`.
    pub client_data: String,
    /// `response.getAuthenticatorData()`.
    pub authenticator_data: String,
}

/// What `navigator.credentials.get` gave; each in base64url.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed {
    /// The credential's ID.
    pub id: String,
    /// `response.clientDataJSON`.
    pub client_data: String,
    /// `response.authenticatorData`.
    pub authenticator_data: String,
    /// `response.signature`.
    pub signature: String,
}

/// What the browser says it asked the passkey for. It can hold more, which is no matter.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientData {
    r#type: String,
    challenge: String,
    origin: String,
    #[serde(default)]
    cross_origin: bool,
}

/// Why a passkey or its signature does not do.
pub type Why = &'static str;

/// Bytes as the page sends and gets them.
pub fn encode(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

/// The bytes of what [`encode`] made.
pub(crate) fn decode(text: &str) -> Result<Vec<u8>, Why> {
    BASE64.decode(text).map_err(|_| "it is no base64url")
}

/// The challenge a signature answers, to look it up by; nothing here is checked yet.
pub fn challenge_of(signed: &Signed) -> Option<Vec<u8>> {
    let data: ClientData = serde_json::from_slice(&decode(&signed.client_data).ok()?).ok()?;
    decode(&data.challenge).ok()
}

fn check_client(data: &[u8], kind: &str, challenge: &[u8], site: Site) -> Result<(), Why> {
    let data: ClientData =
        serde_json::from_slice(data).map_err(|_| "its client data is not what a browser makes")?;
    if data.r#type != kind {
        return Err("it was made for something else");
    }
    if decode(&data.challenge)? != challenge {
        return Err("it answers another challenge");
    }
    if data.origin != site.origin || data.cross_origin {
        return Err("it was made on another page");
    }
    Ok(())
}

/// Checks whom `data` is for and that the phone knew its owner; returns its flags and its count.
fn check_authenticator(data: &[u8], site: Site) -> Result<(u8, u32), Why> {
    let Some((head, _)) = data.split_at_checked(37) else {
        return Err("its authenticator data is too short");
    };
    if head[..32] != Sha256::digest(site.name.as_bytes())[..] {
        return Err("it is for another name");
    }
    let flags = head[32];
    if flags & PRESENT == 0 || flags & VERIFIED == 0 {
        return Err("the phone did not check a fingerprint or the screen lock");
    }
    Ok((flags, u32::from_be_bytes([head[33], head[34], head[35], head[36]])))
}

/// The passkey a phone made for `site` over `challenge`.
pub fn register(made: &Made, challenge: &[u8], site: Site) -> Result<Passkey, Why> {
    check_client(&decode(&made.client_data)?, "webauthn.create", challenge, site)?;
    let data = decode(&made.authenticator_data)?;
    let (flags, count) = check_authenticator(&data, site)?;
    if flags & HOLDS_KEY == 0 {
        return Err("it holds no key");
    }
    let short = "its authenticator data is too short";
    // 16 bytes say what kind of authenticator it is, which nobody vouches for.
    let rest = data.get(37 + 16..).ok_or(short)?;
    let (length, rest) = rest.split_at_checked(2).ok_or(short)?;
    let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
    let (id, rest) = rest.split_at_checked(length).ok_or(short)?;
    if id.is_empty() || id.len() > 1023 || encode(id) != made.id {
        return Err("its ID is not that of its key");
    }
    let key = rest
        .strip_prefix(&KEY_START)
        .and_then(|rest| rest.split_at_checked(32))
        .and_then(|(x, rest)| Some((x, rest.strip_prefix(&KEY_MIDDLE)?.get(..32)?)))
        .map(|(x, y)| [&[0x04], x, y].concat())
        .ok_or("its key is not the ES256 the page asks for")?;
    Ok(Passkey { id: made.id.clone(), key, count })
}

/// Checks that `passkey` signed `challenge` on `site`, after the phone checked its owner; returns
/// the count to keep.
pub fn check(
    signed: &Signed,
    passkey: &Passkey,
    challenge: &[u8],
    site: Site,
) -> Result<u32, Why> {
    if signed.id != passkey.id {
        return Err("it is another passkey than the one this phone was paired with");
    }
    let client = decode(&signed.client_data)?;
    check_client(&client, "webauthn.get", challenge, site)?;
    let data = decode(&signed.authenticator_data)?;
    let (_, count) = check_authenticator(&data, site)?;
    let message = [&data[..], &Sha256::digest(&client)[..]].concat();
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &passkey.key)
        .verify(&message, &decode(&signed.signature)?)
        .map_err(|_| "its signature is wrong")?;
    // One that counts goes up with every signature; one that is synced says 0 each time.
    if (count, passkey.count) != (0, 0) && count <= passkey.count {
        return Err("it signed more often than it says, so there is a copy of it");
    }
    Ok(count)
}

#[cfg(test)]
pub(crate) mod tests {
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::{Value, json};

    use super::*;

    const SITE: Site = Site { origin: "https://bots.example:8443", name: "bots.example" };

    /// A phone's passkey, in software.
    pub(crate) struct Finger {
        key: EcdsaKeyPair,
        pub id: Vec<u8>,
        pub count: u32,
        pub flags: u8,
        pub name: String,
    }

    impl Finger {
        pub(crate) fn new(name: &str) -> Self {
            let random = SystemRandom::new();
            let how = &ECDSA_P256_SHA256_ASN1_SIGNING;
            let made = EcdsaKeyPair::generate_pkcs8(how, &random).unwrap();
            let key = EcdsaKeyPair::from_pkcs8(how, made.as_ref(), &random).unwrap();
            let flags = PRESENT | VERIFIED;
            Finger { key, id: vec![7; 20], count: 0, flags, name: name.into() }
        }

        fn data(&self, flags: u8) -> Vec<u8> {
            let name = Sha256::digest(self.name.as_bytes());
            [&name[..], &[flags], &self.count.to_be_bytes()].concat()
        }

        pub(crate) fn make(&self, client: Value) -> Made {
            let point = self.key.public_key().as_ref();
            let data = [
                &self.data(self.flags | HOLDS_KEY)[..],
                &[0; 16],
                &(self.id.len() as u16).to_be_bytes(),
                &self.id,
                &KEY_START,
                &point[1..33],
                &KEY_MIDDLE,
                &point[33..],
            ]
            .concat();
            Made {
                id: encode(&self.id),
                client_data: encode(client.to_string().as_bytes()),
                authenticator_data: encode(&data),
            }
        }

        pub(crate) fn sign(&self, client: Value) -> Signed {
            let (client, data) = (client.to_string(), self.data(self.flags));
            let message = [&data[..], &Sha256::digest(client.as_bytes())[..]].concat();
            let signature = self.key.sign(&SystemRandom::new(), &message).unwrap();
            Signed {
                id: encode(&self.id),
                client_data: encode(client.as_bytes()),
                authenticator_data: encode(&data),
                signature: encode(signature.as_ref()),
            }
        }
    }

    pub(crate) fn client(kind: &str, challenge: &[u8], origin: &str) -> Value {
        json!({ "type": kind, "challenge": encode(challenge), "origin": origin,
                "crossOrigin": false, "other_keys_can_be_added_here": "do not compare" })
    }

    fn made(finger: &Finger) -> Result<Passkey, Why> {
        let client = client("webauthn.create", b"pair", SITE.origin);
        register(&finger.make(client), b"pair", SITE)
    }

    #[test]
    fn a_passkey_signs_what_it_is_asked_and_nothing_else_passes() {
        let mut finger = Finger::new(SITE.name);
        let passkey = made(&finger).unwrap();
        assert_eq!((passkey.key.len(), passkey.count), (65, 0));
        let asked = || client("webauthn.get", b"unlock", SITE.origin);
        let verify = |signed: &Signed| check(signed, &passkey, b"unlock", SITE);
        assert_eq!(challenge_of(&finger.sign(asked())).unwrap(), b"unlock");
        assert_eq!(verify(&finger.sign(asked())), Ok(0));

        let with = |field: &str, value: Value| {
            let mut client = asked();
            client[field] = value;
            finger.sign(client)
        };
        for (signed, why) in [
            (with("type", json!("webauthn.create")), "something else"),
            (with("challenge", json!(encode(b"other"))), "another challenge"),
            (with("origin", json!("https://bots.example")), "another page"),
            (with("crossOrigin", json!(true)), "another page"),
        ] {
            let refused = verify(&signed).unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
        let mut swapped = finger.sign(asked());
        let claims = client("webauthn.get", b"other", SITE.origin).to_string();
        swapped.client_data = encode(claims.as_bytes());
        assert!(check(&swapped, &passkey, b"other", SITE).unwrap_err().contains("signature"));
        let mut other = Finger::new(SITE.name);
        assert!(verify(&other.sign(asked())).unwrap_err().contains("signature"));
        other.id = vec![8; 20];
        assert!(verify(&other.sign(asked())).unwrap_err().contains("another passkey"));
        for flags in [0, PRESENT, VERIFIED] {
            finger.flags = flags;
            let refused = verify(&finger.sign(asked())).unwrap_err();
            assert!(refused.contains("fingerprint"), "{flags}: {refused}");
        }
        finger.flags = PRESENT | VERIFIED;
        finger.name = "evil.example".into();
        assert!(verify(&finger.sign(asked())).unwrap_err().contains("another name"));
    }

    #[test]
    fn a_count_that_does_not_go_up_is_a_copy_and_none_at_all_is_fine() {
        let mut finger = Finger::new(SITE.name);
        finger.count = 5;
        let mut passkey = made(&finger).unwrap();
        let sign = |finger: &Finger| finger.sign(client("webauthn.get", b"x", SITE.origin));
        finger.count = 6;
        assert_eq!(check(&sign(&finger), &passkey, b"x", SITE), Ok(6));
        passkey.count = 6;
        for count in [6, 5, 0] {
            finger.count = count;
            assert!(check(&sign(&finger), &passkey, b"x", SITE).unwrap_err().contains("copy"));
        }
        passkey.count = 0;
        assert_eq!(check(&sign(&finger), &passkey, b"x", SITE), Ok(0));
    }

    #[test]
    fn what_is_no_passkey_is_refused_whatever_its_shape() {
        let mut finger = Finger::new(SITE.name);
        let good = finger.make(client("webauthn.create", b"pair", SITE.origin));
        let data = decode(&good.authenticator_data).unwrap();
        for length in 0..data.len() {
            let cut = Made { authenticator_data: encode(&data[..length]), ..good.clone() };
            assert!(register(&cut, b"pair", SITE).is_err(), "cut at {length}");
        }
        let more = encode(&[&data[..], b"more"].concat());
        let longer = Made { authenticator_data: more, ..good.clone() };
        assert!(register(&longer, b"pair", SITE).is_ok(), "extensions follow the key");
        let mut kind = data.clone();
        kind[37 + 16 + 2 + 20 + 4] = 0x27;
        let kind = Made { authenticator_data: encode(&kind), ..good.clone() };
        assert!(register(&kind, b"pair", SITE).unwrap_err().contains("ES256"));
        let named = Made { id: encode(b"another"), ..good.clone() };
        assert!(register(&named, b"pair", SITE).unwrap_err().contains("ID"));
        for odd in ["", "!", "bm90IGpzb24"] {
            let odd = Made { client_data: odd.into(), ..good.clone() };
            assert!(register(&odd, b"pair", SITE).is_err());
        }
        finger.flags = PRESENT;
        assert!(made(&finger).unwrap_err().contains("fingerprint"));
    }
}
