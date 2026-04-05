use openssl::symm::{Cipher, Crypter, Mode};
use std::fs;
use std::io::Write;

const KEY_SIZE: usize = 32;
const IV_SIZE: usize = 16;

pub struct EncryptionManager {
    key: [u8; KEY_SIZE],
    iv: [u8; IV_SIZE],
}

impl EncryptionManager {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let config_dir = dirs::config_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap().join(".config"))
            .join("recap");

        fs::create_dir_all(&config_dir)?;

        let key_file = config_dir.join("encryption.key");
        let iv_file = config_dir.join("encryption.iv");

        let (key, iv) = if key_file.exists() && iv_file.exists() {
            // Load existing keys
            let key = fs::read(key_file)?;
            let iv = fs::read(iv_file)?;

            if key.len() != KEY_SIZE || iv.len() != IV_SIZE {
                return Err("Invalid key/iv size".into());
            }

            let mut key_arr = [0u8; KEY_SIZE];
            let mut iv_arr = [0u8; IV_SIZE];
            key_arr.copy_from_slice(&key);
            iv_arr.copy_from_slice(&iv);

            (key_arr, iv_arr)
        } else {
            // Generate new keys
            let key = Self::generate_random_bytes(KEY_SIZE);
            let iv = Self::generate_random_bytes(IV_SIZE);

            fs::write(key_file, &key)?;
            fs::write(iv_file, &iv)?;

            (key, iv)
        };

        Ok(Self { key, iv })
    }

    fn generate_random_bytes(size: usize) -> [u8; KEY_SIZE] {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let mut bytes = [0u8; KEY_SIZE];
        rng.fill(&mut bytes[..size.min(KEY_SIZE)]);
        bytes
    }

    pub fn encrypt(&self, data: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let cipher = Cipher::aes_256_cbc();
        let mut crypter = Crypter::new(cipher, Mode::Encrypt, &self.key, Some(&self.iv))?;

        let mut encrypted = vec![0; data.len() + cipher.block_size()];
        let count = crypter.update(data, &mut encrypted)?;
        let rest = crypter.finalize(&mut encrypted[count..])?;
        encrypted.truncate(count + rest);

        Ok(encrypted)
    }

    pub fn decrypt(&self, encrypted_data: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let cipher = Cipher::aes_256_cbc();
        let mut crypter = Crypter::new(cipher, Mode::Decrypt, &self.key, Some(&self.iv))?;

        let mut decrypted = vec![0; encrypted_data.len() + cipher.block_size()];
        let count = crypter.update(encrypted_data, &mut decrypted)?;
        let rest = crypter.finalize(&mut decrypted[count..])?;
        decrypted.truncate(count + rest);

        Ok(decrypted)
    }
}

pub fn secure_erase_file(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    if path.exists() {
        // Overwrite with random data before deleting
        let size = path.metadata()?.len();
        if size > 0 {
            let mut file = fs::OpenOptions::new().write(true).open(path)?;
            use rand::Rng;
            let mut rng = rand::thread_rng();
            let random_data: Vec<u8> = (0..size).map(|_| rng.gen::<u8>()).collect();
            file.write_all(&random_data)?;
        }
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn is_sensitive_command(cmd: &str) -> bool {
    let sensitive_keywords = [
        "password",
        "passwd",
        "secret",
        "token",
        "key",
        "credentials",
        "auth",
        "login",
        "sudo",
        "aws_access",
        "aws_secret",
        "database_url",
        "mysql",
        "psql",
        "ssh",
        "scp",
        "gpg",
    ];

    let cmd_lower = cmd.to_lowercase();
    sensitive_keywords.iter().any(|kw| cmd_lower.contains(kw))
}
