use super::{CodeState, Desktop, ScanState};
use anyhow::{Result, ensure};
use std::{
    fs,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

pub(super) fn desktop() -> Result<Desktop> {
    let w = Desktop::new()?;
    w.on_filled(|field| !field.trim().is_empty() && !field.contains(['\r', '\n']));
    Ok(w)
}

pub(super) fn reset_challenge(w: &Desktop) {
    w.set_answer("".into());
    w.set_activation_password("".into());
    w.set_auth_busy(false);
    w.set_auth_switching(false);
    w.set_secret(false);
    w.set_code_state(CodeState::Idle);
    w.set_scan_state(ScanState::Ended);
    w.set_qr(Default::default());
}

// Order matches the scan buttons in app.slint.
pub(super) fn scan_command(provider: usize) -> Option<&'static str> {
    match provider {
        0 => Some("wecom-ui"),
        1 => Some("wechat-ui"),
        _ => None,
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(super) enum Method {
    #[default]
    Scan,
    Phone,
    Email,
}

impl Method {
    pub fn from_tab(index: usize) -> Result<Self> {
        match index {
            0 => Ok(Self::Scan),
            1 => Ok(Self::Phone),
            2 => Ok(Self::Email),
            _ => anyhow::bail!("未知登录方式"),
        }
    }
}

// Only account identifiers belong here. Challenge responses never enter this struct.
#[derive(Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct LoginPrefs {
    pub method: Method,
    phone: String,
    email: String,
}

impl LoginPrefs {
    pub fn load(dir: &Path) -> Result<Self> {
        let data = match fs::read(dir.join("login.dat")) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let plaintext = user_data(data, false)?;
        Ok(toml::from_str(std::str::from_utf8(&plaintext)?)?)
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let sealed = user_data(toml::to_string(self)?.into_bytes(), true)?;
        let tmp = dir.join(format!("login.{}.tmp", std::process::id()));
        fs::write(&tmp, sealed)?;
        fs::rename(tmp, dir.join("login.dat"))?;
        Ok(())
    }

    // Capture the outgoing field before changing the selected tab. Clearing
    // a field forgets that account; a partial edit doesn't replace a saved one.
    pub fn select(&mut self, next: Method, outgoing: &str) -> bool {
        let value = outgoing.trim();
        let mut changed = next != self.method;
        let slot = match self.method {
            Method::Phone
                if value.is_empty()
                    || (value.len() == 11 && value.bytes().all(|b| b.is_ascii_digit())) =>
            {
                Some(&mut self.phone)
            }
            Method::Email
                if value.is_empty()
                    || (!value.chars().any(char::is_whitespace)
                        && value.split_once('@').is_some_and(|(name, domain)| {
                            !name.is_empty() && !domain.is_empty() && !domain.contains('@')
                        })) =>
            {
                Some(&mut self.email)
            }
            _ => None,
        };
        if let Some(slot) = slot
            && slot != value
        {
            *slot = value.to_owned();
            changed = true;
        }
        self.method = next;
        changed
    }

    pub fn prefill(&self, w: &Desktop) {
        w.set_tab(self.method as i32);
        w.set_account(
            match self.method {
                Method::Phone => self.phone.as_str(),
                Method::Email => self.email.as_str(),
                Method::Scan => "",
            }
            .into(),
        );
        reset_challenge(w);
    }
}

// DPAPI defaults to the current Windows user. Never fall back to plain text.
fn user_data(mut data: Vec<u8>, protect: bool) -> Result<Vec<u8>> {
    ensure!(!data.is_empty(), "empty login preferences");
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input stays live for the call. DPAPI owns the returned allocation
    // until LocalFree, so copy exactly cbData bytes before releasing it.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(!output.pbData.is_null(), "missing DPAPI output");
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remember_accounts_and_method_separately() {
        let mut prefs = LoginPrefs::default();
        assert!(prefs.method == Method::Scan);
        assert!(prefs.select(Method::Phone, ""));
        assert!(prefs.select(Method::Email, " 10000000000 "));
        assert!(prefs.select(Method::Scan, "user@example.invalid"));
        assert!(prefs.method == Method::Scan);
        prefs.select(Method::Phone, "");
        assert!(!prefs.select(Method::Phone, "1234"));
        assert_eq!(prefs.phone, "10000000000");
        assert!(prefs.select(Method::Email, ""));
        assert!(prefs.phone.is_empty());
        assert_eq!(prefs.email, "user@example.invalid");
    }

    #[test]
    fn encrypted_preferences_survive_restart() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "szut-login-test-{}-{}",
            std::process::id(),
            chrono::Local::now().timestamp_micros()
        ));
        fs::create_dir(&dir)?;
        let mut prefs = LoginPrefs::load(&dir)?;
        prefs.select(Method::Phone, "");
        prefs.select(Method::Email, "10000000000");
        prefs.save(&dir)?;
        prefs.select(Method::Email, "user@example.invalid");
        prefs.save(&dir)?;
        let path = dir.join("login.dat");
        let bytes = fs::read(&path)?;
        let raw = String::from_utf8_lossy(&bytes);
        assert!(!raw.contains("10000000000") && !raw.contains("user@example.invalid"));
        assert!(LoginPrefs::load(&dir)? == prefs);
        fs::write(&path, b"invalid")?;
        assert!(LoginPrefs::load(&dir).is_err());
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
