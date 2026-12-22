//! Keys, signatures, and encrypted names.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use hl_core::{AccountId, MachineId};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use snow::params::DHChoice;
use snow::resolvers::{CryptoResolver as _, DefaultResolver};
use std::fmt;
use zeroize::Zeroizing;

/// The longest name anyone can give, in characters.
const MAX_NAME: usize = 100;
/// The longest encrypted name: four bytes per character, a nonce, a tag, and base64.
const MAX_SEALED: usize = 600;
const NAME_CONTEXT: &[u8] = b"hyperlattice name v1";

macro_rules! public_bytes {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(into = "String", try_from = "String")]
        pub struct $name(pub [u8; 32]);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&encode(&self.0))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(self, f)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.to_string()
            }
        }

        impl TryFrom<String> for $name {
            type Error = &'static str;

            fn try_from(text: String) -> Result<Self, Self::Error> {
                decode(&text).map(|bytes| Self(*bytes)).ok_or("not 32 bytes of base64")
            }
        }
    };
}

public_bytes!(
    /// Checks a machine's or an invitation's signatures.
    SignKey
);
public_bytes!(
    /// Encrypts streams to a machine.
    NoiseKey
);
public_bytes!(
    /// Identifies an entry of a member list, and with it every entry before it.
    EntryHash
);
public_bytes!(
    /// The hash of an organization's first entry.
    OrganizationId
);

pub(crate) fn encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn decode<const N: usize>(text: &str) -> Option<Zeroizing<[u8; N]>> {
    let bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(text).ok()?);
    Some(Zeroizing::new(bytes.as_slice().try_into().ok()?))
}

pub(crate) fn random<const N: usize>() -> Zeroizing<[u8; N]> {
    let mut bytes = Zeroizing::new([0; N]);
    // Without random numbers no key would be safe, so there is nothing sensible left to do.
    getrandom::fill(bytes.as_mut_slice()).expect("the operating system has no random numbers");
    bytes
}

pub(crate) fn hash(context: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(context);
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

/// An ID that nobody else can claim, because it follows from a key.
fn id(context: &[u8], parts: &[&[u8]]) -> uuid::Uuid {
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash(context, parts)[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// The account that a person gets with an invitation, or by founding an organization.
pub(crate) fn account(key: &SignKey) -> AccountId {
    AccountId(id(b"hyperlattice account v1\0", &[&key.0]))
}

/// Signs `text` for one purpose. A signature made for another purpose does not pass.
pub(crate) fn sign(key: &SigningKey, purpose: &[u8], text: &str) -> String {
    encode(&key.sign(&[purpose, text.as_bytes()].concat()).to_bytes())
}

pub(crate) fn verify(key: &SignKey, purpose: &[u8], text: &str, signature: &str) -> bool {
    let (Ok(key), Some(signature)) = (VerifyingKey::from_bytes(&key.0), decode(signature)) else {
        return false;
    };
    let message = [purpose, text.as_bytes()].concat();
    key.verify_strict(&message, &Signature::from_bytes(&signature))
        .is_ok()
}

pub(crate) fn public(key: &SigningKey) -> SignKey {
    SignKey(key.verifying_key().to_bytes())
}

/// The public half of a machine's identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keys {
    pub sign: SignKey,
    pub noise: NoiseKey,
}

impl Keys {
    pub fn machine(&self) -> MachineId {
        MachineId(id(
            b"hyperlattice machine v1\0",
            &[&self.sign.0, &self.noise.0],
        ))
    }
}

/// A machine's private keys. They never leave it.
pub struct Identity {
    pub(crate) sign: SigningKey,
    pub(crate) noise: Zeroizing<[u8; 32]>,
    keys: Keys,
}

impl Identity {
    pub fn generate() -> Self {
        Self::from_secrets(&random(), random())
    }

    fn from_secrets(sign: &[u8; 32], noise: Zeroizing<[u8; 32]>) -> Self {
        let sign = SigningKey::from_bytes(sign);
        let mut public_noise = [0; 32];
        // The library is built with this curve, so it is always there.
        let mut curve = DefaultResolver
            .resolve_dh(&DHChoice::Curve25519)
            .expect("Curve25519 is built in");
        curve.set(noise.as_slice());
        public_noise.copy_from_slice(curve.pubkey());
        Self {
            keys: Keys {
                sign: public(&sign),
                noise: NoiseKey(public_noise),
            },
            sign,
            noise,
        }
    }

    /// The text to keep in a file that only this user can read.
    pub fn to_text(&self) -> Zeroizing<String> {
        let mut bytes = Zeroizing::new([0; 64]);
        bytes[..32].copy_from_slice(self.sign.as_bytes());
        bytes[32..].copy_from_slice(self.noise.as_slice());
        Zeroizing::new(encode(bytes.as_slice()))
    }

    pub fn from_text(text: &str) -> Option<Self> {
        let bytes = decode::<64>(text.trim())?;
        let mut sign = Zeroizing::new([0; 32]);
        let mut noise = Zeroizing::new([0; 32]);
        sign.copy_from_slice(&bytes[..32]);
        noise.copy_from_slice(&bytes[32..]);
        Some(Self::from_secrets(&sign, noise))
    }

    pub fn keys(&self) -> Keys {
        self.keys
    }

    pub fn machine(&self) -> MachineId {
        self.keys.machine()
    }
}

/// A name that only members can read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Sealed(String);

impl TryFrom<String> for Sealed {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if text.len() > MAX_SEALED {
            return Err("the name is too long");
        }
        Ok(Self(text))
    }
}

/// Encrypts the names in an organization's member list. Every member has it, and the hub
/// never does.
#[derive(Clone)]
pub struct NameKey(pub(crate) Zeroizing<[u8; 32]>);

impl NameKey {
    pub(crate) fn generate() -> Self {
        Self(random())
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&Key::from(*self.0))
    }

    pub(crate) fn seal(&self, name: &str) -> Sealed {
        let nonce = random::<24>();
        let name = tidy(name);
        let payload = Payload {
            msg: name.as_bytes(),
            aad: NAME_CONTEXT,
        };
        // Encryption only fails for messages of many gigabytes.
        let sealed = self
            .cipher()
            .encrypt(&XNonce::from(*nonce), payload)
            .expect("a name is short");
        Sealed(encode(&[nonce.as_slice(), &sealed].concat()))
    }

    /// A member could have written anything here, so an unreadable name is not an error.
    pub(crate) fn open(&self, sealed: &Sealed) -> String {
        let open = || {
            let bytes = URL_SAFE_NO_PAD.decode(&sealed.0).ok()?;
            let (nonce, sealed) = bytes.split_first_chunk::<24>()?;
            let payload = Payload {
                msg: sealed,
                aad: NAME_CONTEXT,
            };
            let name = self.cipher().decrypt(&XNonce::from(*nonce), payload).ok()?;
            Some(tidy(&String::from_utf8(name).ok()?))
        };
        open()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "unnamed".into())
    }
}

fn tidy(name: &str) -> String {
    name.trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_NAME)
        .collect()
}
