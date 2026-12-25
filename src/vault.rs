//! Encrypts saved SSH passwords, sudo passwords and private keys with XChaCha20-Poly1305 and a random 256-bit key.
//! A quantum computer only halves the strength of such a key, which leaves 128 bits: still out of reach.
//!
//! The key lies outside the data folder, so a copy or backup of that folder gives nothing away. Whoever can read all
//! files of this user can read both: a hub that signs in by itself cannot prevent that.

use crate::remote::Server;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use std::io::{Error, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MARK: &str = "diskbroom-sealed-1:";
const NONCE: usize = 24;

pub struct Vault(XChaCha20Poly1305);

pub fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut b = [0u8; N];
    // Up to 256 bytes always come in one go.
    let n = unsafe { libc::getrandom(b.as_mut_ptr().cast(), N, 0) };
    if n == N as isize { Ok(b) } else { Err(Error::last_os_error()) }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| (b as char).to_digit(16);
    let (pairs, rest) = s.as_bytes().as_chunks::<2>();
    rest.is_empty().then(|| pairs.iter().map(|[a, b]| Some((digit(*a)? * 16 + digit(*b)?) as u8)).collect())?
}

/// `DISKBROOM_KEY_FILE`, a systemd credential named `diskbroom-key`, or a file in the user's config folder.
fn key_file() -> PathBuf {
    let var = |n| std::env::var_os(n).map(PathBuf::from);
    if let Some(p) = var("DISKBROOM_KEY_FILE") {
        return p;
    }
    if let Some(p) = var("CREDENTIALS_DIRECTORY").map(|d| d.join("diskbroom-key")).filter(|p| p.exists()) {
        return p;
    }
    let home = || var("HOME").unwrap_or("/var/lib".into()).join(".config");
    var("XDG_CONFIG_HOME").unwrap_or_else(home).join("diskbroom/key")
}

/// A secret opens only for the login it was saved for. Somebody who can change the server list, but has no key, cannot
/// have a password sent to a machine of their own.
fn bound_to(s: &Server, what: &str) -> Vec<u8> {
    serde_json::to_vec(&(what, &s.id, &s.host, &s.user, s.port, &s.auth)).unwrap_or_default()
}

fn fields(s: &mut Server) -> [(&'static str, &mut String); 3] {
    [("password", &mut s.secret), ("sudo", &mut s.sudo_password), ("key", &mut s.key)]
}

impl Vault {
    pub fn open() -> Result<Vault, Error> {
        Self::at(&key_file())
    }

    /// Makes the key when there is none yet. An unreadable or damaged key is an error and never replaced.
    pub fn at(path: &Path) -> Result<Vault, Error> {
        let text = match std::fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let dir = path.parent().unwrap_or(path);
                std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
                let new = hex(&random::<32>()?);
                match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path) {
                    Ok(mut f) => {
                        // Half a key would stop every later start.
                        f.write_all(new.as_bytes()).and_then(|_| f.sync_all()).inspect_err(|_| drop(std::fs::remove_file(path)))?;
                        std::fs::File::open(dir)?.sync_all()?;
                        new
                    }
                    // Another hub was faster.
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::read_to_string(path)?,
                    Err(e) => return Err(e),
                }
            }
            r => r?,
        };
        let key = unhex(text.trim()).and_then(|k| XChaCha20Poly1305::new_from_slice(&k).ok());
        key.map(Vault).ok_or_else(|| Error::other(format!("{} is not a key of 64 hex digits", path.display())))
    }

    /// The server as it is saved.
    pub fn lock(&self, s: &Server) -> Result<Server, Error> {
        let [secret, sudo_password, key] = fields(&mut s.clone()).map(|(what, text)| self.seal(s, what, text));
        Ok(Server { secret: secret?, sudo_password: sudo_password?, key: key?, ..s.clone() })
    }

    /// Opens a saved server. What does not open becomes empty, and the answer is false.
    pub fn unlock(&self, s: &mut Server) -> bool {
        let saved = s.clone();
        let mut all = true;
        for (what, text) in fields(s) {
            let open = self.unseal(&saved, what, text);
            all &= open.is_some();
            *text = open.unwrap_or_default();
        }
        all
    }

    fn seal(&self, s: &Server, what: &str, text: &str) -> Result<String, Error> {
        if text.is_empty() {
            return Ok(String::new());
        }
        let nonce = random::<NONCE>()?;
        let made = self.0.encrypt(&XNonce::from(nonce), Payload { msg: text.as_bytes(), aad: &bound_to(s, what) });
        let made = made.map_err(|_| Error::other("could not encrypt"))?;
        Ok(format!("{MARK}{}{}", hex(&nonce), hex(&made)))
    }

    /// Text without the mark is from a version that saved it as it is.
    fn unseal(&self, s: &Server, what: &str, text: &str) -> Option<String> {
        let Some(sealed) = text.strip_prefix(MARK) else { return Some(text.into()) };
        let raw = unhex(sealed)?;
        let (nonce, made) = raw.split_first_chunk::<NONCE>()?;
        let open = self.0.decrypt(&XNonce::from(*nonce), Payload { msg: made, aad: &bound_to(s, what) }).ok()?;
        String::from_utf8(open).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_saved_server_shows_no_secret() {
        let d = std::env::temp_dir().join(format!("diskbroom-vault-server-{}", std::process::id()));
        let v = Vault::at(&d.join("key")).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        let s = Server { host: "db".into(), secret: "one".into(), sudo_password: "two".into(), key: "three".into(), ..Default::default() };
        let mut saved = v.lock(&s).unwrap();
        let text = serde_json::to_string(&saved).unwrap();
        assert!(["one", "two", "three"].iter().all(|x| !text.contains(x)));
        // Swapped fields do not open, the rest does.
        let mut swapped = Server { secret: saved.sudo_password.clone(), ..saved.clone() };
        assert!(!v.unlock(&mut swapped));
        assert_eq!((swapped.secret.as_str(), swapped.sudo_password.as_str()), ("", "two"));
        assert!(v.unlock(&mut saved));
        assert_eq!((saved.secret, saved.sudo_password, saved.key), (s.secret, s.sudo_password, s.key));
    }

    #[test]
    fn a_secret_opens_only_with_its_key_and_for_its_login() {
        let d = std::env::temp_dir().join(format!("diskbroom-vault-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let v = Vault::at(&d.join("a/key")).unwrap();
        assert_eq!(std::fs::metadata(d.join("a/key")).unwrap().permissions().mode() & 0o777, 0o600);
        let s = Server { id: "1".into(), host: "db".into(), user: "me".into(), ..Default::default() };
        let made = v.seal(&s, "secret", "päss word").unwrap();
        assert!(made.starts_with(MARK) && !made.contains("word"));
        assert_ne!(made, v.seal(&s, "secret", "päss word").unwrap());
        // The same key file opens it again.
        assert_eq!(Vault::at(&d.join("a/key")).unwrap().unseal(&s, "secret", &made).unwrap(), "päss word");
        assert!(Vault::at(&d.join("b/key")).unwrap().unseal(&s, "secret", &made).is_none());
        assert!(v.unseal(&s, "sudo", &made).is_none());
        assert!(v.unseal(&Server { host: "evil".into(), ..s.clone() }, "secret", &made).is_none());
        for i in MARK.len()..made.len() {
            let mut bad = made.clone().into_bytes();
            bad[i] = if bad[i] == b'0' { b'1' } else { b'0' };
            assert!(v.unseal(&s, "secret", std::str::from_utf8(&bad).unwrap()).is_none(), "{i}");
        }
        assert!(v.unseal(&s, "secret", MARK).is_none() && v.unseal(&s, "secret", &format!("{MARK}é0")).is_none());
        assert_eq!(v.unseal(&s, "secret", "from before").unwrap(), "from before");
        assert_eq!(v.seal(&s, "secret", "").unwrap(), "");
        // A damaged key is not replaced.
        std::fs::write(d.join("a/key"), "short").unwrap();
        assert!(Vault::at(&d.join("a/key")).is_err());
        assert_eq!(std::fs::read(d.join("a/key")).unwrap(), b"short");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
