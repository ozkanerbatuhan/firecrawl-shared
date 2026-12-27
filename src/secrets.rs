//! The Firecrawl key and the local token, encrypted with the signed-in
//! Windows user's own key (DPAPI). Another user, or the same file on another
//! machine, cannot read them.

use serde_json::{json, Value};
use std::path::PathBuf;

pub struct Secrets {
  /// Without one, pages still load on this machine; Firecrawl's cloud
  /// decides what it answers.
  pub api_key: Option<String>,
  pub token: String,
}

/// Shortest token accepted, so that a guessed word is not one.
pub const MIN_TOKEN: usize = 32;

/// Where the log and the stored secrets are kept.
pub fn folder() -> Result<PathBuf, String> {
  let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
  if let Some(folder) = var("FIRECRAWL_SHARED_HOME") {
    return Ok(folder);
  }
  let base = if cfg!(windows) {
    var("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?
  } else {
    var("XDG_STATE_HOME").or_else(|| Some(var("HOME")?.join(".local/state"))).ok_or("HOME is not set")?
  };
  Ok(base.join("firecrawl-shared"))
}

/// Whether `store` has put secrets away here.
pub fn stored() -> bool {
  cfg!(windows) && file().is_ok_and(|path| path.exists())
}

fn file() -> Result<PathBuf, String> {
  Ok(folder()?.join("secrets.dat"))
}

pub fn save(secrets: &Secrets) -> Result<PathBuf, String> {
  let plain = json!({ "apiKey": secrets.api_key, "token": secrets.token }).to_string();
  let path = file()?;
  std::fs::create_dir_all(folder()?).map_err(|e| format!("could not create the data folder: {e}"))?;
  std::fs::write(&path, dpapi::protect(plain.as_bytes())?)
    .map_err(|e| format!("could not write {}: {e}", path.display()))?;
  Ok(path)
}

pub fn load() -> Result<Secrets, String> {
  if !cfg!(windows) {
    return Err(
      "Set FIRECRAWL_SHARED_TOKEN, and FIRECRAWL_API_KEY if you have a key; they can only be stored on Windows so far."
        .into(),
    );
  }
  let path = file()?;
  let sealed = std::fs::read(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
  let plain: Value = serde_json::from_slice(&dpapi::unprotect(&sealed)?).map_err(|_| "the secrets file is damaged")?;
  let field = |name: &str| plain[name].as_str().map(str::to_string);
  Ok(Secrets { api_key: field("apiKey"), token: field("token").ok_or("the secrets file has no token")? })
}

#[cfg(windows)]
mod dpapi {
  use windows_sys::Win32::Foundation::LocalFree;
  use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
  };

  fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
  }

  /// Copy out what Windows allocated, then hand it back.
  fn take(output: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    // SAFETY: the call that filled `output` succeeded, so it points to
    // `cbData` bytes that are ours to free with LocalFree.
    unsafe {
      let copy = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
      LocalFree(output.pbData.cast());
      copy
    }
  }

  pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
    let input = blob(data);
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let none = std::ptr::null();
    // SAFETY: both blobs outlive the call; the optional arguments are null.
    let ok = unsafe {
      CryptProtectData(&input, none, none.cast(), none.cast(), none.cast(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
    };
    if ok == 0 {
      return Err(format!("Windows could not encrypt the secrets: {}", std::io::Error::last_os_error()));
    }
    Ok(take(output))
  }

  pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    let input = blob(data);
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let none: *const u8 = std::ptr::null();
    // SAFETY: both blobs outlive the call; the optional arguments are null.
    let ok = unsafe {
      CryptUnprotectData(
        &input,
        std::ptr::null_mut(),
        none.cast(),
        none.cast(),
        none.cast(),
        CRYPTPROTECT_UI_FORBIDDEN,
        &mut output,
      )
    };
    if ok == 0 {
      return Err(format!("Windows could not decrypt the secrets: {}", std::io::Error::last_os_error()));
    }
    Ok(take(output))
  }
}

#[cfg(not(windows))]
mod dpapi {
  pub fn protect(_: &[u8]) -> Result<Vec<u8>, String> {
    Err("stored secrets need Windows; use FIRECRAWL_SHARED_TOKEN and FIRECRAWL_API_KEY".into())
  }

  pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    protect(data)
  }
}

#[cfg(all(test, windows))]
mod tests {
  use super::dpapi;

  #[test]
  fn sealed_data_opens_again_and_hides_its_content() {
    let sealed = dpapi::protect(b"a secret value").unwrap();
    assert!(!sealed.windows(6).any(|w| w == b"secret"));
    assert_eq!(dpapi::unprotect(&sealed).unwrap(), b"a secret value");
  }
}
