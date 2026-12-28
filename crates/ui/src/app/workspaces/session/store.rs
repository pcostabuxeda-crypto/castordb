//! All filesystem, keychain, encryption and validation work runs off the UI thread.
use super::snapshot::Snapshot;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use std::{
    fs::File,
    io::{Read, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

const CONTEXT: &[u8] = b"CastorDB editor session v1";
const LIMIT: usize = 16 * 1024 * 1024;
const INVALID: &str = "Cannot read the recovery copy. The original was left untouched.";
const KEYCHAIN: &str = "Cannot access the session key in the OS keychain.";
const WRITE: &str = "Could not write the session recovery copy.";

pub struct Store {
    path: PathBuf,
    key: aead::LessSafeKey,
    // Keep ownership across atomic replacements and through the last save.
    _lock: File,
}

fn path() -> Result<PathBuf, String> {
    directories::ProjectDirs::from("", "", "CastorDB")
        .map(|dirs| dirs.data_dir().join("session.bin"))
        .ok_or_else(|| "No local data directory for session restore.".into())
}

fn key(create: bool) -> Result<Vec<u8>, String> {
    let entry = keyring::Entry::new("castordb", "editor-session-v1").map_err(|_| KEYCHAIN)?;
    match entry.get_secret() {
        Ok(secret) => Ok(secret),
        Err(keyring::Error::NoEntry) if create => {
            let mut secret = vec![0; aead::AES_256_GCM.key_len()];
            SystemRandom::new().fill(&mut secret).map_err(|_| KEYCHAIN)?;
            entry.set_secret(&secret).map_err(|_| KEYCHAIN)?;
            Ok(secret)
        }
        _ => Err(KEYCHAIN.into()),
    }
}

impl Store {
    pub(super) fn open(
        path: PathBuf,
        create: bool,
        secret: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(path.parent().ok_or(WRITE)?).map_err(|_| WRITE)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_extension("lock"))
            .map_err(|_| WRITE)?;
        lock.try_lock()
            .map_err(|_| "Session restore is in use by another window.")?;
        if path.try_exists().map_err(|_| INVALID)? == create {
            return Err("The session changed in another window. Restart to reload it.".into());
        }
        let key = aead::UnboundKey::new(&aead::AES_256_GCM, &secret()?).map_err(|_| KEYCHAIN)?;
        Ok(Self {
            path,
            key: aead::LessSafeKey::new(key),
            _lock: lock,
        })
    }

    pub(super) fn load() -> Result<Option<(Arc<Self>, Snapshot)>, String> {
        let path = path()?;
        if !path.try_exists().map_err(|_| INVALID)? {
            return Ok(None);
        }
        let store = Self::open(path, false, || key(false))?;
        let snapshot = store.read()?;
        Ok(Some((Arc::new(store), snapshot)))
    }

    pub(super) fn enable(snapshot: Snapshot) -> Result<(Arc<Self>, bool), String> {
        let store = Self::open(path()?, true, || key(true))?;
        let excluded = store.write(snapshot)?;
        Ok((Arc::new(store), excluded))
    }

    pub(super) fn read(&self) -> Result<Snapshot, String> {
        let mut bytes = Vec::new();
        File::open(&self.path)
            .map_err(|_| INVALID)?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| INVALID)?;
        if bytes.len() > LIMIT {
            return Err(INVALID.into());
        }
        let (prefix, body) = bytes.split_at_mut_checked(aead::NONCE_LEN).ok_or(INVALID)?;
        let nonce = aead::Nonce::try_assume_unique_for_key(prefix).map_err(|_| INVALID)?;
        let plaintext = self
            .key
            .open_in_place(nonce, aead::Aad::from(CONTEXT), body)
            .map_err(|_| INVALID)?;
        let mut snapshot: Snapshot = serde_json::from_slice(plaintext).map_err(|_| INVALID)?;
        snapshot.read_files()?;
        Ok(snapshot)
    }

    pub(super) fn write(&self, mut snapshot: Snapshot) -> Result<bool, String> {
        let excluded = snapshot.exclude_secrets();
        let mut bytes = serde_json::to_vec(&snapshot).map_err(|_| WRITE)?;
        if bytes.len() + aead::NONCE_LEN + self.key.algorithm().tag_len() > LIMIT {
            return Err("Session exceeds 16 MiB. Save large drafts as SQL files.".into());
        }
        let mut nonce = [0; aead::NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| WRITE)?;
        self.key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(CONTEXT),
                &mut bytes,
            )
            .map_err(|_| WRITE)?;
        let mut file =
            tempfile::NamedTempFile::new_in(self.path.parent().ok_or(WRITE)?).map_err(|_| WRITE)?;
        file.write_all(&nonce)
            .and_then(|_| file.write_all(&bytes))
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| WRITE)?;
        // Antivirus and backup tools can hold the file for a moment.
        for _ in 0..5 {
            match file.persist(&self.path) {
                Ok(_) => return Ok(excluded),
                Err(error) => file = error.file,
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(WRITE.into())
    }

    pub(super) fn disable(&self) -> Result<(), String> {
        std::fs::remove_file(&self.path).map_err(|_| "Could not remove the session recovery copy.".into())
    }
}
