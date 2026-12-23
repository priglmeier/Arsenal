//! This server's own key pair. The private key never leaves this computer.

use std::fs;
use std::io;
use std::path::Path;

use crate::files::share_dir;
use crate::net::{noise_error, JOIN_PATTERN};

const IDENTITY_FILE: &str = "identity.key";

pub struct Identity {
    pub private: Vec<u8>,
    /// The public key as 64 hex characters. Other servers know this server by it.
    pub public: String,
}

impl Identity {
    /// Reads the key pair, or creates it the first time.
    pub fn load_or_create(folder: &Path) -> io::Result<Identity> {
        let path = share_dir(folder).join(IDENTITY_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => {
                let mut lines = text.lines();
                let private = lines.next().and_then(from_hex);
                let public = lines.next().and_then(from_hex);
                match (private, public) {
                    (Some(private), Some(public)) if private.len() == 32 && public.len() == 32 => {
                        Ok(Identity { private, public: to_hex(&public) })
                    }
                    _ => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{} is damaged", path.display()),
                    )),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let params = JOIN_PATTERN.parse().map_err(noise_error)?;
                let pair = snow::Builder::new(params).generate_keypair().map_err(noise_error)?;
                let public = to_hex(&pair.public);
                write_private(&path, &format!("{}\n{public}\n", to_hex(&pair.private)))?;
                Ok(Identity { private: pair.private, public })
            }
            Err(err) => Err(err),
        }
    }
}

/// On Linux only this user can read the file.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_pair_is_created_once_and_kept() {
        let dir = std::env::temp_dir().join(format!("arsenal-share-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(share_dir(&dir)).unwrap();
        let first = Identity::load_or_create(&dir).unwrap();
        let second = Identity::load_or_create(&dir).unwrap();
        assert_eq!(first.public.len(), 64);
        assert_eq!((first.private, first.public), (second.private, second.public));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(share_dir(&dir).join(IDENTITY_FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
