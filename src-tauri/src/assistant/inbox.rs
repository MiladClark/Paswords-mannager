//! Sealed drop box for logins captured while the vault is locked.
//!
//! The vault keeps an X25519 secret key encrypted under its data key. Only the
//! public half is available while locked, so captured logins can be encrypted
//! to the vault without the master password, and nobody can read them back
//! without unlocking it.
use crate::vault::{self, Result};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const KDF_LABEL: &[u8] = b"passwards:v1:inbox-kdf";

/// One decision made in the desktop assistant, applied at the next unlock.
#[derive(Clone, Default, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InboxOp {
    /// "new", "update", "add" or "replace".
    pub action: String,
    /// Target item, empty for "new".
    pub item: String,
    /// Target login inside the item: empty for the main login.
    pub login: String,
    /// Canonical origin of the page where the login was entered.
    pub url: String,
    pub username: String,
    pub password: String,
    pub title: String,
    pub captured_at: u64,
}

impl InboxOp {
    pub fn validate(&self) -> Result<()> {
        if !matches!(self.action.as_str(), "new" | "update" | "add" | "replace")
            || self.item.len() > 128
            || self.login.len() > 64
            || self.url.len() > 4096
            || self.username.len() > 2048
            || self.password.is_empty()
            || self.password.len() > 4096
            || self.title.len() > 512
        {
            return Err("invalidEntry".into());
        }
        crate::vault::canonical_origin(&self.url)?;
        Ok(())
    }
}

pub fn generate() -> Result<(Zeroizing<[u8; 32]>, [u8; 32])> {
    let mut secret = Zeroizing::new([0u8; 32]);
    OsRng
        .try_fill_bytes(secret.as_mut())
        .map_err(|_| "randomError")?;
    let public = PublicKey::from(&StaticSecret::from(*secret)).to_bytes();
    Ok((secret, public))
}

pub fn public_of(secret: &[u8; 32]) -> [u8; 32] {
    PublicKey::from(&StaticSecret::from(*secret)).to_bytes()
}

fn derive(shared: &[u8; 32], ephemeral: &[u8; 32], recipient: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(KDF_LABEL).map_err(|_| "cryptoError")?;
    mac.update(shared);
    mac.update(ephemeral);
    mac.update(recipient);
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&mac.finalize().into_bytes());
    Ok(key)
}

/// ephemeral public key (32) || XChaCha20-Poly1305 nonce (24) || ciphertext.
pub fn seal_to(recipient: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let (ephemeral, ephemeral_public) = generate()?;
    let shared = StaticSecret::from(*ephemeral).diffie_hellman(&PublicKey::from(*recipient));
    if !shared.was_contributory() {
        return Err("cryptoError".into());
    }
    let key = derive(shared.as_bytes(), &ephemeral_public, recipient)?;
    let mut output = ephemeral_public.to_vec();
    output.extend(vault::seal(&key, plaintext, aad)?);
    Ok(output)
}

pub fn open(secret: &[u8; 32], data: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if data.len() < 32 + 40 {
        return Err("damagedVault".into());
    }
    let mut ephemeral = [0u8; 32];
    ephemeral.copy_from_slice(&data[..32]);
    let shared = StaticSecret::from(*secret).diffie_hellman(&PublicKey::from(ephemeral));
    if !shared.was_contributory() {
        return Err("damagedVault".into());
    }
    let key = derive(shared.as_bytes(), &ephemeral, &public_of(secret))?;
    vault::unseal(&key, &data[32..], aad)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sealed_records_open_only_with_the_vault_secret_and_matching_context() {
        let (secret, public) = generate().unwrap();
        let (other, _) = generate().unwrap();
        let sealed = seal_to(&public, b"fictional captured login", b"record-a").unwrap();
        assert!(!sealed.windows(9).any(|w| w == b"fictional"));
        assert_eq!(&**open(&secret, &sealed, b"record-a").unwrap(), b"fictional captured login");
        assert!(open(&secret, &sealed, b"record-b").is_err());
        assert!(open(&other, &sealed, b"record-a").is_err());
        let mut broken = sealed.clone();
        broken[40] ^= 1;
        assert!(open(&secret, &broken, b"record-a").is_err());
        assert!(seal_to(&[0; 32], b"x", b"a").is_err());
        assert_eq!(public_of(&secret), public);
    }
}
