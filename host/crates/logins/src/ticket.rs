//! The one-time ticket: the login, encrypted so that only the browser helper Helm started can
//! open it, and only for one lease.
//!
//! `v1.<nonce>.<sealed>`, base64url without padding. The key is HMAC-SHA256 of
//! `saved-login ticket v1` under the secret Helm and that helper share; `sealed` is AES-256-GCM
//! with the lease key in the associated data. The worker that passes it on cannot read it.

use crate::secret::Password;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::Serialize;
use sha2::Sha256;
use zeroize::Zeroizing;

const KEY_LABEL: &[u8] = b"saved-login ticket v1";
const AAD_PREFIX: &str = "saved-login|v1|";

/// What a ticket holds, in the order the helper's format writes it.
#[derive(Serialize)]
struct Plain<'a> {
    id: &'a str,
    iat: u64,
    origins: &'a [String],
    label: &'a str,
    username: &'a str,
    password: &'a str,
}

pub struct Ticket<'a> {
    /// 32 hex characters; the helper takes each once.
    pub id: &'a str,
    /// The second it was made: valid for one minute from it.
    pub issued_at: u64,
    pub origins: &'a [String],
    pub label: &'a str,
    pub username: &'a str,
    pub password: &'a Password,
}

/// Seal `t` for `lease_key` under `grant_secret`. `nonce` must be fresh and random.
pub fn seal(
    grant_secret: &str,
    lease_key: &str,
    t: &Ticket<'_>,
    nonce: [u8; 12],
) -> Result<String, &'static str> {
    const NO: &str = "The sign-in ticket could not be made.";
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(grant_secret.as_bytes()).map_err(|_| NO)?;
    mac.update(KEY_LABEL);
    let key = Zeroizing::new(<[u8; 32]>::from(mac.finalize().into_bytes()));
    let cipher = Aes256Gcm::new_from_slice(key.as_slice()).map_err(|_| NO)?;
    // Sized up front, so the text is never copied by a growing buffer and left behind.
    let mut plain = Zeroizing::new(Vec::with_capacity(32 * 1024));
    serde_json::to_writer(
        &mut *plain,
        &Plain {
            id: t.id,
            iat: t.issued_at,
            origins: t.origins,
            label: t.label,
            username: t.username,
            password: t.password.expose(),
        },
    )
    .map_err(|_| NO)?;
    let aad = format!("{AAD_PREFIX}{lease_key}");
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plain,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| NO)?;
    let b64 = &base64::engine::general_purpose::URL_SAFE_NO_PAD;
    Ok(format!("v1.{}.{}", b64.encode(nonce), b64.encode(sealed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared test vector: the helper's own tests hold the same values.
    #[test]
    fn the_shared_vector() {
        let password = Password::new("dummy-P\u{e4}ssword \"1\"\\2".into()).unwrap();
        let origins = [
            "https://shop.example".to_owned(),
            "https://www.shop.example".to_owned(),
        ];
        let got = seal(
            "test-grant-secret-0123456789abcdefghijklmnop",
            "test-lease-key-0123456789abcdefghijklmnopqr",
            &Ticket {
                id: "00112233445566778899aabbccddeeff",
                issued_at: 1_800_000_000,
                origins: &origins,
                label: "shop.example",
                username: "dummy@example.com",
                password: &password,
            },
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        )
        .unwrap();
        assert_eq!(got, "v1.AAECAwQFBgcICQoL.s48N5ZPiQlCqUO4_XhpyQS4iYs3V0QJ_qqbznlaIINgchIi55yWTQrUqIKiufGkb60ZXPq3-15GAoE4SimIBVhi75LWknIKcqNITpqA5Z2D_lxv9m0yPboD3Vr6aMsolqYIJfac6Zf1dSQFJxHurAhsGa7IY4jET6XLIW-YES29nIlz08ZtU-6Y8FF_Utx3p8NNYkbRjyO6kw3UOlifuKOsnu_2CMrYLGIILI_SFPoOXhioHXiQp6O678j8xNo5yPO7HjcOuNt7kkAF6OsJWnSwJQMilRhdXg-3uS53yTCAsW6S7");
        assert_eq!(format!("{password:?}"), "Password(..)");
    }
}
