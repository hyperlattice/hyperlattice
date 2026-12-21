//! Hub addresses and invitation links.

use crate::keys::{NameKey, OrganizationId, decode, encode};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;
use tokio_tungstenite::tungstenite::http::Uri;
use zeroize::Zeroizing;

/// Where a hub is, such as `wss://hub.example.com`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Address(String);

impl Address {
    pub(crate) fn is_encrypted(&self) -> bool {
        self.0.starts_with("wss:")
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Address> for String {
    fn from(address: Address) -> Self {
        address.0
    }
}

impl TryFrom<String> for Address {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl FromStr for Address {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        const EXAMPLE: &str = "a hub address looks like wss://hub.example.com";
        let text = text.trim().trim_end_matches('/');
        if text.contains('#') {
            return Err(EXAMPLE.into());
        }
        let uri: Uri = text.parse().map_err(|_| EXAMPLE)?;
        let plain = uri
            .authority()
            .is_some_and(|authority| !authority.as_str().contains('@'));
        let (Some(host), true, None) = (uri.host(), plain, uri.query()) else {
            return Err(EXAMPLE.into());
        };
        match uri.scheme_str() {
            Some("wss") => Ok(Self(text.into())),
            Some("ws") if is_nearby(host) => Ok(Self(text.into())),
            Some("ws") => Err(
                "ws:// is not encrypted and only works for localhost and private addresses; \
                 use wss://"
                    .into(),
            ),
            _ => Err(EXAMPLE.into()),
        }
    }
}

/// Whether the host is this machine or on a private network, where TLS can be left out.
fn is_nearby(host: &str) -> bool {
    match host.trim_matches(['[', ']']).parse() {
        Ok(IpAddr::V4(address)) => {
            let [first, second, ..] = address.octets();
            address.is_loopback()
                || address.is_private()
                // Tailscale and other shared address space.
                || (first == 100 && (64..128).contains(&second))
        }
        Ok(IpAddr::V6(address)) => address.is_loopback() || address.is_unique_local(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

/// An invitation for one machine. Whoever has it can join, so its text is a secret.
pub struct Link {
    pub address: Address,
    pub(crate) organization: OrganizationId,
    pub(crate) invitation: SigningKey,
    pub(crate) names: NameKey,
}

impl Link {
    /// The secrets come after a `#`, which programs do not send to servers. The address stays
    /// `wss://` so that no browser opens it: a page from the hub could read the rest.
    pub fn to_text(&self) -> Zeroizing<String> {
        let mut secrets = Zeroizing::new([0; 96]);
        secrets[..32].copy_from_slice(&self.organization.0);
        secrets[32..64].copy_from_slice(self.invitation.as_bytes());
        secrets[64..].copy_from_slice(self.names.0.as_slice());
        let secrets = Zeroizing::new(encode(secrets.as_slice()));
        Zeroizing::new(format!("{}/#{}", self.address, *secrets))
    }
}

impl FromStr for Link {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        const BAD: &str = "this is not a complete invitation link; copy all of it";
        let (address, secrets) = text.trim().split_once('#').ok_or(BAD)?;
        let secrets = decode::<96>(secrets).ok_or(BAD)?;
        let part = |from: usize| {
            let mut part = Zeroizing::new([0; 32]);
            part.copy_from_slice(&secrets[from..from + 32]);
            part
        };
        Ok(Self {
            address: address.parse()?,
            organization: OrganizationId(*part(0)),
            invitation: SigningKey::from_bytes(&part(32)),
            names: NameKey(part(64)),
        })
    }
}
