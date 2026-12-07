use crate::{core_bridge::CoreHandle, i18n::collate_error};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::AeadInPlace};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chrono::Utc;
use collate_core::error::AppError;
use rand::RngCore;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::UNIX_EPOCH,
};
use url::Url;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

const MASTER_KEY_FILE: &str = "vault.key";
const MASTER_KEY_BYTES: usize = 32;
const GCM_IV_BYTES: usize = 12;
const GCM_TAG_BYTES: usize = 16;

fn ref_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$").unwrap()
    })
}

fn env_var_shape_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,127}$").unwrap())
}

fn env_var_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:^|_)API_?KEY(?:_|$)").unwrap())
}

fn env_var_prefix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^COLLATE_").unwrap())
}

fn key_prefix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([A-Za-z]{2,4}-)").unwrap())
}

#[derive(Serialize, Deserialize)]
struct MasterKeyEnvelope {
    v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alg: Option<String>,
    key: String,
}

impl Drop for MasterKeyEnvelope {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

#[cfg(windows)]
mod win_dpapi {
    use std::{ffi::c_void, ptr};
    use zeroize::{Zeroize, Zeroizing};

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[repr(C)]
    pub(super) struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    struct LocalBlobGuard {
        ptr: *mut u8,
        len: usize,
        zeroize_on_drop: bool,
    }

    impl Drop for LocalBlobGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                if self.zeroize_on_drop && self.len > 0 {
                    unsafe {
                        std::slice::from_raw_parts_mut(self.ptr, self.len).zeroize();
                    }
                }
                unsafe {
                    LocalFree(self.ptr.cast());
                }
            }
        }
    }

    pub fn protect(plain: &[u8]) -> std::io::Result<Vec<u8>> {
        let len = u32::try_from(plain.len())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "blob too large"))?;
        let input = DataBlob {
            cb_data: len,
            pb_data: plain.as_ptr().cast_mut(),
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &raw const input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let guard = LocalBlobGuard {
            ptr: output.pb_data,
            len: output.cb_data as usize,
            zeroize_on_drop: false,
        };
        let slice = unsafe { std::slice::from_raw_parts(guard.ptr, guard.len) };
        Ok(slice.to_vec())
    }

    pub fn unprotect(cipher: &[u8]) -> std::io::Result<Zeroizing<Vec<u8>>> {
        let len = u32::try_from(cipher.len())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "blob too large"))?;
        let input = DataBlob {
            cb_data: len,
            pb_data: cipher.as_ptr().cast_mut(),
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &raw const input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let guard = LocalBlobGuard {
            ptr: output.pb_data,
            len: output.cb_data as usize,
            zeroize_on_drop: true,
        };
        let slice = unsafe { std::slice::from_raw_parts(guard.ptr, guard.len) };
        Ok(Zeroizing::new(slice.to_vec()))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretEnvelope {
    v: u32,
    alg: String,
    iv: String,
    tag: String,
    ciphertext: String,
    hint: String,
    updated_at: String,
}

#[derive(Clone)]
struct CachedMasterKey {
    key: Zeroizing<[u8; MASTER_KEY_BYTES]>,
    stamp: FileStamp,
}

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    mtime_nanos: u128,
    #[cfg(unix)]
    ino: u64,
}

fn file_stamp(meta: &fs::Metadata) -> FileStamp {
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    FileStamp {
        size: meta.len(),
        mtime_nanos,
        #[cfg(unix)]
        ino: std::os::unix::fs::MetadataExt::ino(meta),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretInspection {
    pub status: &'static str,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ResolveKeyOverride {
    /// 可选约束：调用方声明的凭据模式必须与已保存配置一致（仅用于校验，绝不放行未保存凭据）。
    pub expected_auth_mode: Option<String>,
    /// 可选约束：调用方声明的环境变量名必须与已保存配置一致（仅用于校验，解析仍以已保存记录为准）。
    pub expected_env_var: Option<String>,
    /// 可选约束：调用方声明的请求地址必须与已保存配置同源。
    pub expected_base_url: Option<String>,
}

/// 校验模型服务基础 URL：仅允许 https 或本机回环 http，禁止携带凭据、查询串与片段。
pub fn validate_provider_endpoint(base: &str) -> Result<Url, AppError> {
    let mut parsed = Url::parse(base)
        .map_err(|_| collate_error("INVALID_ARGUMENT", "provider.invalidUrl", &[]))?;
    let is_local_http = parsed.scheme() == "http"
        && matches!(
            parsed.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        );
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.scheme() != "https" && !is_local_http)
    {
        return Err(collate_error("INVALID_ARGUMENT", "provider.unsafeUrl", &[]));
    }
    let clean = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(&format!("{clean}/chat/completions"));
    Ok(parsed)
}

pub fn normalize_api_key(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.bytes().any(|b| b <= 0x1f || b == 0x7f) {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "credentials.keyControlChars",
            &[],
        ));
    }
    if trimmed.len() > 8192 {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "credentials.keyTooLong",
            &[],
        ));
    }
    Ok(trimmed.to_string())
}

pub fn mask_api_key(key: &str) -> String {
    let normalized = key.trim();
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() < 8 {
        return "••••".to_string();
    }
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    if let Some(cap) = key_prefix_regex().captures(normalized)
        && let Some(m) = cap.get(1)
        && chars.len() >= m.as_str().chars().count() + 8
    {
        return format!("{}••••{suffix}", m.as_str());
    }
    format!("••••{suffix}")
}

pub fn is_valid_env_var_name(name: Option<&str>) -> bool {
    let Some(raw) = name else { return false };
    let trimmed = raw.trim();
    env_var_shape_regex().is_match(trimmed)
        && (env_var_token_regex().is_match(trimmed) || env_var_prefix_regex().is_match(trimmed))
}

pub fn resolve_env_key(env_var: Option<&str>) -> Result<String, AppError> {
    let name = env_var.map(str::trim).unwrap_or("");
    if !is_valid_env_var_name(Some(name)) {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "credentials.invalidEnvVarName",
            &[],
        ));
    }
    let raw = std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| {
            collate_error(
                "AUTH_REQUIRED",
                "credentials.envVarMissing",
                &[("name", name)],
            )
        })?;
    normalize_api_key(&raw)
}

pub fn has_env_key(env_var: Option<&str>) -> bool {
    let Some(name) = env_var.map(str::trim) else {
        return false;
    };
    if !is_valid_env_var_name(Some(name)) {
        return false;
    }
    std::env::var(name)
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
}

fn assert_secret_ref(secret_ref: &str) -> Result<&str, AppError> {
    if !ref_regex().is_match(secret_ref) {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "credentials.invalidSecretRef",
            &[],
        ));
    }
    Ok(secret_ref)
}

fn envelope_aad(secret_ref: &str) -> Vec<u8> {
    format!("collate-credential-v1:{secret_ref}").into_bytes()
}

enum ParsedMasterKey {
    V1Plain(Zeroizing<[u8; MASTER_KEY_BYTES]>),
    #[cfg(windows)]
    V2Dpapi(Zeroizing<[u8; MASTER_KEY_BYTES]>),
}

impl ParsedMasterKey {
    fn into_key(self) -> Zeroizing<[u8; MASTER_KEY_BYTES]> {
        match self {
            Self::V1Plain(k) => k,
            #[cfg(windows)]
            Self::V2Dpapi(k) => k,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MasterKeyParseError {
    Corrupt,
    DpapiUnreadable,
}

impl MasterKeyParseError {
    fn into_app_error(self) -> AppError {
        match self {
            Self::Corrupt => collate_error("AUTH_REQUIRED", "credentials.masterKeyCorrupt", &[]),
            Self::DpapiUnreadable => {
                collate_error("AUTH_REQUIRED", "credentials.masterKeyUnreadable", &[])
            }
        }
    }
}

fn parse_master_key(raw: &[u8]) -> Result<ParsedMasterKey, MasterKeyParseError> {
    let parsed: MasterKeyEnvelope =
        serde_json::from_slice(raw).map_err(|_| MasterKeyParseError::Corrupt)?;
    let decoded = Zeroizing::new(
        B64.decode(&parsed.key)
            .map_err(|_| MasterKeyParseError::Corrupt)?,
    );
    if parsed.v == 1 && parsed.alg.is_none() {
        let arr: [u8; MASTER_KEY_BYTES] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| MasterKeyParseError::Corrupt)?;
        return Ok(ParsedMasterKey::V1Plain(Zeroizing::new(arr)));
    }
    if parsed.v == 2 && parsed.alg.as_deref() == Some("dpapi") {
        #[cfg(windows)]
        {
            let plain =
                win_dpapi::unprotect(&decoded).map_err(|_| MasterKeyParseError::DpapiUnreadable)?;
            let arr: [u8; MASTER_KEY_BYTES] = plain
                .as_slice()
                .try_into()
                .map_err(|_| MasterKeyParseError::Corrupt)?;
            return Ok(ParsedMasterKey::V2Dpapi(Zeroizing::new(arr)));
        }
        #[cfg(not(windows))]
        {
            if !decoded.is_empty() {
                return Err(MasterKeyParseError::DpapiUnreadable);
            }
        }
    }
    Err(MasterKeyParseError::Corrupt)
}

fn encode_master_key(key: &[u8; MASTER_KEY_BYTES]) -> Result<Zeroizing<Vec<u8>>, AppError> {
    #[cfg(windows)]
    let payload = {
        let protected = win_dpapi::protect(key).map_err(|e| {
            collate_error(
                "STORAGE_ERROR",
                "credentials.masterKeyWriteFailed",
                &[("code", &e.kind().to_string())],
            )
        })?;
        MasterKeyEnvelope {
            v: 2,
            alg: Some("dpapi".to_string()),
            key: B64.encode(protected),
        }
    };
    #[cfg(not(windows))]
    let payload = MasterKeyEnvelope {
        v: 1,
        alg: None,
        key: B64.encode(key),
    };
    let encoded = serde_json::to_vec(&payload)
        .map_err(|e| AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string()))?;
    Ok(Zeroizing::new(encoded))
}

enum ParsedEnvelope {
    V1(SecretEnvelope),
    Legacy,
    Corrupt,
}

fn parse_envelope(raw: &[u8]) -> ParsedEnvelope {
    let Ok(text) = std::str::from_utf8(raw) else {
        return ParsedEnvelope::Legacy;
    };
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return ParsedEnvelope::Legacy;
    }
    let Ok(parsed) = serde_json::from_str::<SecretEnvelope>(trimmed) else {
        return ParsedEnvelope::Corrupt;
    };
    if parsed.v != 1 || parsed.alg != "aes-256-gcm" {
        return ParsedEnvelope::Corrupt;
    }
    let iv_ok = B64
        .decode(&parsed.iv)
        .is_ok_and(|b| b.len() == GCM_IV_BYTES);
    let tag_ok = B64
        .decode(&parsed.tag)
        .is_ok_and(|b| b.len() == GCM_TAG_BYTES);
    if !iv_ok || !tag_ok {
        return ParsedEnvelope::Corrupt;
    }
    ParsedEnvelope::V1(parsed)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// 本地凭据信封库（与旧版 `userData/secrets/` 格式 100% 字节级兼容）。
pub struct CredentialVault {
    dir: PathBuf,
    cached_master: Mutex<Option<CachedMasterKey>>,
}

impl CredentialVault {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            cached_master: Mutex::new(None),
        }
    }

    pub fn file_path(&self, secret_ref: &str) -> Result<PathBuf, AppError> {
        let id = assert_secret_ref(secret_ref)?;
        Ok(self.dir.join(format!("{id}.bin")))
    }

    fn master_key_path(&self) -> PathBuf {
        self.dir.join(MASTER_KEY_FILE)
    }

    fn ensure_secure_dir(&self) -> Result<(), AppError> {
        fs::create_dir_all(&self.dir).map_err(|e| {
            collate_error(
                "STORAGE_ERROR",
                "credentials.dirPermissionFailed",
                &[("code", &e.kind().to_string())],
            )
        })?;
        set_mode(&self.dir, 0o700).map_err(|e| {
            collate_error(
                "STORAGE_ERROR",
                "credentials.dirPermissionFailed",
                &[("code", &e.kind().to_string())],
            )
        })?;
        // 顺手回补历史遗留的 vault.key 与 *.bin 文件权限，防止旧版本留下的宽权限文件持续暴露。
        #[cfg(unix)]
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let is_sensitive = name == MASTER_KEY_FILE
                    || name
                        .strip_suffix(".bin")
                        .is_some_and(|stem| ref_regex().is_match(stem));
                if is_sensitive {
                    let _ = set_mode(&entry.path(), 0o600);
                }
            }
        }
        Ok(())
    }

    fn ensure_master_key(
        &self,
        create_if_missing: bool,
    ) -> Result<Zeroizing<[u8; MASTER_KEY_BYTES]>, AppError> {
        let key_path = self.master_key_path();
        let mut cache = self.cached_master.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.as_ref() {
            if let Ok(meta) = fs::metadata(&key_path)
                && file_stamp(&meta) == cached.stamp
            {
                return Ok(cached.key.clone());
            }
            *cache = None;
        }
        match fs::read(&key_path) {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                // 回补旧版本遗留主密钥文件权限，不因只读文件系统阻断读取。
                let _ = set_mode(&key_path, 0o600);
                match parse_master_key(&raw) {
                    Ok(parsed) => {
                        #[cfg(windows)]
                        let needs_dpapi_upgrade = matches!(parsed, ParsedMasterKey::V1Plain(_));
                        let key = parsed.into_key();
                        // Windows 下检测到旧版 v1 明文 vault.key 时，原子升级为 DPAPI v2 封装（失败不阻断读取）。
                        #[cfg(windows)]
                        if needs_dpapi_upgrade && let Ok(upgraded) = encode_master_key(&key) {
                            let temp = self
                                .dir
                                .join(format!("{MASTER_KEY_FILE}.{}.tmp", Uuid::new_v4()));
                            let wrote = fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&temp)
                                .and_then(|mut f| {
                                    f.write_all(&upgraded)?;
                                    f.sync_all()
                                });
                            if wrote.is_ok() {
                                if fs::rename(&temp, &key_path).is_err() {
                                    let _ = fs::remove_file(&temp);
                                }
                            } else {
                                let _ = fs::remove_file(&temp);
                            }
                        }
                        let meta = fs::metadata(&key_path).map_err(|e| {
                            collate_error(
                                "STORAGE_ERROR",
                                "credentials.masterKeyReadFailed",
                                &[("code", &e.kind().to_string())],
                            )
                        })?;
                        *cache = Some(CachedMasterKey {
                            key: key.clone(),
                            stamp: file_stamp(&meta),
                        });
                        return Ok(key);
                    }
                    Err(MasterKeyParseError::DpapiUnreadable) if create_if_missing => {
                        // 跨设备/跨账户/跨平台迁移来的 DPAPI 密文在本机永久无法解密；
                        // 用户主动写入新 API Key 时归档旧密文并轮换本机新主密钥，避免无法重新保存。
                        let backup = self.dir.join(format!("{MASTER_KEY_FILE}.unreadable.bak"));
                        if fs::rename(&key_path, &backup).is_err() {
                            return Err(MasterKeyParseError::DpapiUnreadable.into_app_error());
                        }
                    }
                    Err(err) => {
                        return Err(err.into_app_error());
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create_if_missing {
                    return Err(collate_error(
                        "AUTH_REQUIRED",
                        "credentials.masterKeyMissing",
                        &[],
                    ));
                }
            }
            Err(e) => {
                return Err(collate_error(
                    "STORAGE_ERROR",
                    "credentials.masterKeyReadFailed",
                    &[("code", &e.kind().to_string())],
                ));
            }
        }

        self.ensure_secure_dir()?;
        let mut fresh = Zeroizing::new([0u8; MASTER_KEY_BYTES]);
        rand::thread_rng().fill_bytes(&mut *fresh);
        let encoded = encode_master_key(&fresh)?;

        let open_res = {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            opts.open(&key_path)
        };
        match open_res {
            Ok(mut f) => {
                f.write_all(&encoded)
                    .and_then(|_| f.sync_all())
                    .map_err(|e| {
                        collate_error(
                            "STORAGE_ERROR",
                            "credentials.masterKeyWriteFailed",
                            &[("code", &e.kind().to_string())],
                        )
                    })?;
                set_mode(&key_path, 0o600).map_err(|e| {
                    collate_error(
                        "STORAGE_ERROR",
                        "credentials.masterKeyWriteFailed",
                        &[("code", &e.kind().to_string())],
                    )
                })?;
                let meta = fs::metadata(&key_path).map_err(|e| {
                    collate_error(
                        "STORAGE_ERROR",
                        "credentials.masterKeyReadFailed",
                        &[("code", &e.kind().to_string())],
                    )
                })?;
                *cache = Some(CachedMasterKey {
                    key: fresh.clone(),
                    stamp: file_stamp(&meta),
                });
                Ok(fresh)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let raw = Zeroizing::new(fs::read(&key_path).map_err(|err| {
                    collate_error(
                        "STORAGE_ERROR",
                        "credentials.masterKeyReadFailed",
                        &[("code", &err.kind().to_string())],
                    )
                })?);
                let key = parse_master_key(&raw)
                    .map_err(MasterKeyParseError::into_app_error)?
                    .into_key();
                let meta = fs::metadata(&key_path).map_err(|err| {
                    collate_error(
                        "STORAGE_ERROR",
                        "credentials.masterKeyReadFailed",
                        &[("code", &err.kind().to_string())],
                    )
                })?;
                *cache = Some(CachedMasterKey {
                    key: key.clone(),
                    stamp: file_stamp(&meta),
                });
                Ok(key)
            }
            Err(e) => Err(collate_error(
                "STORAGE_ERROR",
                "credentials.masterKeyWriteFailed",
                &[("code", &e.kind().to_string())],
            )),
        }
    }

    pub fn write(&self, secret_ref: &str, raw_key: &str) -> Result<(), AppError> {
        let id = assert_secret_ref(secret_ref)?;
        let normalized = Zeroizing::new(normalize_api_key(raw_key)?);
        if normalized.is_empty() {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "credentials.keyEmpty",
                &[],
            ));
        }
        let master = self.ensure_master_key(true)?;
        let mut iv = [0u8; GCM_IV_BYTES];
        rand::thread_rng().fill_bytes(&mut iv);
        let cipher = Aes256Gcm::new_from_slice(&*master)
            .map_err(|_| collate_error("STORAGE_ERROR", "generic.operationFailed", &[]))?;
        let aad = envelope_aad(id);
        let mut buf = Zeroizing::new(normalized.as_bytes().to_vec());
        let tag = cipher
            .encrypt_in_place_detached(Nonce::from_slice(&iv), &aad, &mut buf)
            .map_err(|_| collate_error("STORAGE_ERROR", "generic.operationFailed", &[]))?;

        let envelope = SecretEnvelope {
            v: 1,
            alg: "aes-256-gcm".to_string(),
            iv: B64.encode(iv),
            tag: B64.encode(tag),
            ciphertext: B64.encode(&*buf),
            hint: mask_api_key(&normalized),
            updated_at: Utc::now().to_rfc3339(),
        };
        let encoded = serde_json::to_vec(&envelope).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;

        self.ensure_secure_dir()?;
        let target = self.file_path(id)?;
        let temp = self.dir.join(format!("{id}.bin.{}.tmp", Uuid::new_v4()));
        {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&temp).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            file.write_all(&encoded)
                .and_then(|_| file.sync_all())
                .map_err(|e| {
                    AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
                })?;
        }
        set_mode(&temp, 0o600).map_err(|e| {
            let _ = fs::remove_file(&temp);
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        fs::rename(&temp, &target).map_err(|e| {
            let _ = fs::remove_file(&temp);
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })
    }

    fn decrypt_envelope(&self, id: &str, env: &SecretEnvelope) -> Result<String, AppError> {
        let master = self.ensure_master_key(false)?;
        let iv = B64
            .decode(&env.iv)
            .map_err(|_| collate_error("AUTH_REQUIRED", "credentials.secretDecryptFailed", &[]))?;
        let tag = B64
            .decode(&env.tag)
            .map_err(|_| collate_error("AUTH_REQUIRED", "credentials.secretDecryptFailed", &[]))?;
        let mut buf =
            Zeroizing::new(B64.decode(&env.ciphertext).map_err(|_| {
                collate_error("AUTH_REQUIRED", "credentials.secretDecryptFailed", &[])
            })?);
        let cipher = Aes256Gcm::new_from_slice(&*master)
            .map_err(|_| collate_error("AUTH_REQUIRED", "credentials.secretDecryptFailed", &[]))?;
        let aad = envelope_aad(id);
        cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&iv),
                &aad,
                &mut buf,
                aes_gcm::Tag::from_slice(&tag),
            )
            .map_err(|_| collate_error("AUTH_REQUIRED", "credentials.secretDecryptFailed", &[]))?;
        let plain =
            Zeroizing::new(String::from_utf8(std::mem::take(&mut *buf)).map_err(|_| {
                collate_error("AUTH_REQUIRED", "credentials.secretDecryptFailed", &[])
            })?);
        normalize_api_key(&plain)
    }

    pub fn read(&self, secret_ref: &str) -> Result<String, AppError> {
        let id = assert_secret_ref(secret_ref)?;
        let raw = fs::read(self.file_path(id)?).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                collate_error("AUTH_REQUIRED", "credentials.secretMissing", &[])
            } else {
                collate_error(
                    "STORAGE_ERROR",
                    "credentials.secretReadFailed",
                    &[("code", &e.kind().to_string())],
                )
            }
        })?;
        match parse_envelope(&raw) {
            ParsedEnvelope::Legacy => Err(collate_error(
                "AUTH_REQUIRED",
                "credentials.secretLegacy",
                &[],
            )),
            ParsedEnvelope::Corrupt => Err(collate_error(
                "AUTH_REQUIRED",
                "credentials.secretCorrupt",
                &[],
            )),
            ParsedEnvelope::V1(env) => self.decrypt_envelope(id, &env),
        }
    }

    pub fn inspect(&self, secret_ref: &str) -> Result<SecretInspection, AppError> {
        let id = assert_secret_ref(secret_ref)?;
        let raw = match fs::read(self.file_path(id)?) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SecretInspection {
                    status: "missing",
                    hint: None,
                });
            }
            Err(_) => {
                return Ok(SecretInspection {
                    status: "corrupt",
                    hint: None,
                });
            }
        };
        match parse_envelope(&raw) {
            ParsedEnvelope::Legacy => Ok(SecretInspection {
                status: "legacy",
                hint: None,
            }),
            ParsedEnvelope::Corrupt => Ok(SecretInspection {
                status: "corrupt",
                hint: None,
            }),
            ParsedEnvelope::V1(env) => match self.decrypt_envelope(id, &env) {
                Ok(plain) => {
                    let plain = Zeroizing::new(plain);
                    if !plain.is_empty() {
                        Ok(SecretInspection {
                            status: "ok",
                            hint: Some(env.hint),
                        })
                    } else {
                        Ok(SecretInspection {
                            status: "corrupt",
                            hint: Some(env.hint),
                        })
                    }
                }
                _ => Ok(SecretInspection {
                    status: "corrupt",
                    hint: Some(env.hint),
                }),
            },
        }
    }

    pub fn remove(&self, secret_ref: &str) -> Result<(), AppError> {
        let path = self.file_path(secret_ref)?;
        if let Err(e) = fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(AppError::i18n(
                "STORAGE_ERROR",
                "generic.operationFailed",
                e.to_string(),
            ));
        }
        Ok(())
    }

    pub fn gc(&self, active_refs: &[String]) -> Result<usize, AppError> {
        let keep: HashSet<String> = active_refs
            .iter()
            .filter(|r| ref_regex().is_match(r))
            .map(|r| format!("{r}.bin"))
            .collect();
        let entries = match fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => {
                return Err(AppError::i18n(
                    "STORAGE_ERROR",
                    "generic.operationFailed",
                    e.to_string(),
                ));
            }
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == MASTER_KEY_FILE || keep.contains(&name) {
                continue;
            }
            let is_secret_bin = name
                .strip_suffix(".bin")
                .is_some_and(|stem| ref_regex().is_match(stem));
            let is_secret_tmp = name.contains(".bin.") && name.ends_with(".tmp");
            if !is_secret_bin && !is_secret_tmp {
                continue;
            }
            if fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

pub struct ProfileCredentialService {
    core: CoreHandle,
    vault: CredentialVault,
    /// 串行化密文库写入/删除与启动期孤儿 GC，避免启动瞬间保存新配置被 GC 误删。
    vault_lock: tokio::sync::Mutex<()>,
}

impl ProfileCredentialService {
    pub fn new(core: CoreHandle, vault: CredentialVault) -> Self {
        Self {
            core,
            vault,
            vault_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub async fn gc(&self) -> Result<usize, AppError> {
        let _guard = self.vault_lock.lock().await;
        let val = self.core.call("profiles.secretRefs", json!({})).await?;
        let refs: Vec<String> = val
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        self.vault.gc(&refs)
    }

    pub async fn list(&self) -> Result<Value, AppError> {
        let profiles = self.core.call("profiles.list", json!({})).await?;
        let secret_map_val = self.core.call("profiles.secretMap", json!({})).await?;
        let secret_map: HashMap<String, String> = secret_map_val
            .as_object()
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();

        let mut out = Vec::new();
        for mut profile in profiles.as_array().cloned().unwrap_or_default() {
            let id = profile
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mode = profile
                .pointer("/config/authMode")
                .and_then(Value::as_str)
                .unwrap_or("stored")
                .to_string();
            let env_var = profile
                .pointer("/config/envVar")
                .and_then(Value::as_str)
                .map(String::from);

            let mut key_status = "none";
            let mut key_hint: Option<String> = None;
            if let Some(secret_ref) = secret_map.get(&id) {
                match self.vault.inspect(secret_ref) {
                    Ok(insp) => {
                        key_status = insp.status;
                        key_hint = insp.hint;
                    }
                    Err(_) => {
                        key_status = "corrupt";
                    }
                }
            }
            if let Some(obj) = profile.as_object_mut() {
                obj.insert("keyStatus".to_string(), json!(key_status));
                if let Some(hint) = key_hint {
                    obj.insert("keyHint".to_string(), json!(hint));
                }
                if mode == "env" {
                    obj.insert(
                        "envReady".to_string(),
                        json!(has_env_key(env_var.as_deref())),
                    );
                }
            }
            out.push(profile);
        }
        Ok(Value::Array(out))
    }

    pub async fn save(&self, input: Value) -> Result<Value, AppError> {
        let _guard = self.vault_lock.lock().await;
        let name = input
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 80)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?
            .to_string();
        let mut config = input
            .get("config")
            .cloned()
            .filter(Value::is_object)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        let base_url = config
            .get("baseUrl")
            .and_then(Value::as_str)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "provider.invalidUrl", &[]))?;
        let new_origin = validate_provider_endpoint(base_url)?.origin();

        let auth_mode = config
            .get("authMode")
            .and_then(Value::as_str)
            .unwrap_or("stored")
            .to_string();
        if !matches!(auth_mode.as_str(), "stored" | "env" | "none") {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "generic.invalidArgument",
                &[],
            ));
        }
        let env_var = config
            .get("envVar")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(String::from);
        if auth_mode == "env" && !is_valid_env_var_name(env_var.as_deref()) {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "credentials.invalidEnvVarSave",
                &[],
            ));
        }
        if let Some(cfg_obj) = config.as_object_mut() {
            cfg_obj.insert("authMode".to_string(), json!(auth_mode));
            if auth_mode == "env" {
                if let Some(ref ev) = env_var {
                    cfg_obj.insert("envVar".to_string(), json!(ev));
                }
            } else {
                cfg_obj.remove("envVar");
            }
        }

        let mut key_input: Option<String> = match input.get("apiKey").and_then(Value::as_str) {
            None => None,
            Some("") => Some(String::new()),
            Some(raw) => Some(normalize_api_key(raw)?),
        };
        let requested_id = input
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let profile_id = requested_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let existing = if requested_id.is_some() {
            self.core
                .call("profiles.credential", json!({ "id": profile_id }))
                .await?
        } else {
            Value::Null
        };
        let previous: Option<String> = existing
            .get("secretRef")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);

        // 凭据绑定源（Origin-bound）：更换 baseUrl 域名时绝不静默沿用旧域名的已存 API Key 或环境变量名。
        if requested_id.is_some() && !existing.is_null() {
            let origin_changed = match existing
                .pointer("/config/baseUrl")
                .and_then(Value::as_str)
                .and_then(|u| validate_provider_endpoint(u).ok())
            {
                Some(prev_url) => prev_url.origin() != new_origin,
                None => true,
            };
            if origin_changed {
                if key_input.is_none() && previous.is_some() {
                    if auth_mode == "stored" {
                        return Err(collate_error(
                            "INVALID_ARGUMENT",
                            "profiles.rekeyRequiredOnOriginChange",
                            &[],
                        ));
                    }
                    // 切换到 env/none 且同时跨源变更 baseUrl 时自动撤销旧密文，防止后续切回 stored 复用旧 Key。
                    key_input = Some(String::new());
                }
                let prev_mode = existing
                    .pointer("/config/authMode")
                    .and_then(Value::as_str)
                    .unwrap_or("stored");
                let prev_env = existing
                    .pointer("/config/envVar")
                    .and_then(Value::as_str)
                    .map(str::trim);
                let confirm_origin = input
                    .get("confirmOriginChange")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if auth_mode == "env"
                    && prev_mode == "env"
                    && prev_env.is_some()
                    && prev_env == env_var.as_deref()
                    && !confirm_origin
                {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "profiles.envOriginChangeConfirmRequired",
                        &[],
                    ));
                }
            }
        }

        let Some(key_val) = key_input else {
            return self
                .core
                .call(
                    "profiles.save",
                    json!({ "id": profile_id, "name": name, "config": config }),
                )
                .await;
        };

        let next_ref = if key_val.is_empty() {
            None
        } else {
            let fresh = Uuid::new_v4().to_string();
            self.vault.write(&fresh, &key_val)?;
            Some(fresh)
        };

        let save_res = self
            .core
            .call(
                "profiles.save",
                json!({
                    "id": profile_id,
                    "name": name,
                    "config": config,
                    "secretRef": next_ref,
                }),
            )
            .await;
        match save_res {
            Ok(result) => {
                if let Some(prev) = previous
                    && next_ref.as_deref() != Some(prev.as_str())
                {
                    let _ = self.vault.remove(&prev);
                }
                Ok(result)
            }
            Err(err) => {
                if let Some(new_ref) = next_ref {
                    let _ = self.vault.remove(&new_ref);
                }
                Err(err)
            }
        }
    }

    pub async fn disable(&self, id: &str) -> Result<Value, AppError> {
        let _guard = self.vault_lock.lock().await;
        let previous: Option<String> = self
            .core
            .call("profiles.secretRef", json!({ "id": id }))
            .await?
            .as_str()
            .map(String::from);
        self.core
            .call("profiles.disable", json!({ "id": id }))
            .await?;
        if let Some(prev) = previous {
            let _ = self.vault.remove(&prev);
        }
        Ok(Value::Null)
    }

    pub async fn resolve_key(
        &self,
        profile_id: &str,
        override_opt: Option<&ResolveKeyOverride>,
    ) -> Result<String, AppError> {
        if profile_id.is_empty() {
            if override_opt.and_then(|o| o.expected_auth_mode.as_deref()) == Some("env") {
                return Err(collate_error(
                    "FORBIDDEN_IPC",
                    "profiles.envFetchRequiresSaved",
                    &[],
                ));
            }
            return Err(collate_error(
                "EXECUTOR_NOT_CONFIGURED",
                "profiles.missingOrDisabled",
                &[],
            ));
        }
        let record = self
            .core
            .call("profiles.credential", json!({ "id": profile_id }))
            .await?;
        if record.is_null() {
            return Err(collate_error(
                "EXECUTOR_NOT_CONFIGURED",
                "profiles.missingOrDisabled",
                &[],
            ));
        }
        if let Some(expected_base) = override_opt.and_then(|o| o.expected_base_url.as_deref()) {
            let saved_base = record
                .pointer("/config/baseUrl")
                .and_then(Value::as_str)
                .unwrap_or("");
            let req_origin = validate_provider_endpoint(expected_base)?.origin();
            let saved_origin = validate_provider_endpoint(saved_base)?.origin();
            if req_origin != saved_origin {
                return Err(collate_error(
                    "FORBIDDEN_IPC",
                    "profiles.crossOriginForbidden",
                    &[],
                ));
            }
        }
        let mode = record
            .pointer("/config/authMode")
            .and_then(Value::as_str)
            .unwrap_or("stored");
        if let Some(expected_mode) = override_opt.and_then(|o| o.expected_auth_mode.as_deref())
            && mode != expected_mode
        {
            return Err(collate_error(
                "FORBIDDEN_IPC",
                "profiles.envFetchRequiresSaved",
                &[],
            ));
        }
        match mode {
            "none" => Ok(String::new()),
            "env" => {
                let saved_env = record
                    .pointer("/config/envVar")
                    .and_then(Value::as_str)
                    .map(str::trim);
                if let Some(expected_env) = override_opt
                    .and_then(|o| o.expected_env_var.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && saved_env != Some(expected_env)
                {
                    return Err(collate_error(
                        "FORBIDDEN_IPC",
                        "profiles.envFetchRequiresSaved",
                        &[],
                    ));
                }
                resolve_env_key(saved_env)
            }
            _ => match record.get("secretRef").and_then(Value::as_str) {
                Some(secret_ref) if !secret_ref.is_empty() => self.vault.read(secret_ref),
                _ => Ok(String::new()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn vault_round_trip_inspect_tamper_and_gc() {
        let dir = tempdir().unwrap();
        let vault = CredentialVault::new(dir.path().join("secrets"));
        let r1 = Uuid::new_v4().to_string();
        let r2 = Uuid::new_v4().to_string();

        vault.write(&r1, "sk-test-1234567890abcd").unwrap();
        vault.write(&r2, "sk-orphan-99999999").unwrap();

        assert_eq!(vault.read(&r1).unwrap(), "sk-test-1234567890abcd");
        let insp = vault.inspect(&r1).unwrap();
        assert_eq!(insp.status, "ok");
        assert_eq!(insp.hint.as_deref(), Some("sk-••••abcd"));

        // 篡改密文应被 GCM 认证标签拒绝
        let bin_path = vault.file_path(&r1).unwrap();
        let mut env: Value = serde_json::from_slice(&fs::read(&bin_path).unwrap()).unwrap();
        env["ciphertext"] = json!(B64.encode(b"tampered-bytes"));
        fs::write(&bin_path, serde_json::to_vec(&env).unwrap()).unwrap();
        assert_eq!(vault.inspect(&r1).unwrap().status, "corrupt");
        assert!(vault.read(&r1).is_err());

        // GC 只保留活跃引用，清掉孤儿 r2
        let removed = vault.gc(std::slice::from_ref(&r1)).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(vault.inspect(&r2).unwrap().status, "missing");
    }

    #[test]
    fn unreadable_dpapi_master_key_reports_clear_error_and_recovers_on_write() {
        let dir = tempdir().unwrap();
        let secrets_dir = dir.path().join("secrets");
        fs::create_dir_all(&secrets_dir).unwrap();
        let vault = CredentialVault::new(secrets_dir.clone());
        let r1 = Uuid::new_v4().to_string();
        vault.write(&r1, "sk-old-machine-12345678").unwrap();

        // 模拟从另一台 Windows 设备/账户迁移来的 DPAPI v2 vault.key（当前环境无法解密）。
        let foreign_dpapi = serde_json::to_vec(&json!({
            "v": 2,
            "alg": "dpapi",
            "key": B64.encode(b"foreign-dpapi-ciphertext-payload"),
        }))
        .unwrap();
        fs::write(secrets_dir.join(MASTER_KEY_FILE), &foreign_dpapi).unwrap();

        let err = vault.read(&r1).unwrap_err();
        assert_eq!(err.code, "AUTH_REQUIRED");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("credentials.masterKeyUnreadable")
        );
        assert_eq!(vault.inspect(&r1).unwrap().status, "corrupt");

        // 用户主动写入新 API Key 时，应归档旧 DPAPI 密文并轮换本机主密钥，不再卡死在报错里。
        let r2 = Uuid::new_v4().to_string();
        vault.write(&r2, "sk-fresh-reconfigured-9999").unwrap();
        assert_eq!(vault.read(&r2).unwrap(), "sk-fresh-reconfigured-9999");
        assert_eq!(
            fs::read(secrets_dir.join(format!("{MASTER_KEY_FILE}.unreadable.bak"))).unwrap(),
            foreign_dpapi
        );

        // 真正损坏的 JSON/base64 仍明确报 masterKeyCorrupt，不走 DPAPI 归档分支。
        fs::write(
            secrets_dir.join(MASTER_KEY_FILE),
            br#"{"v":1,"key":"!!!not-base64!!!"}"#,
        )
        .unwrap();
        let corrupt_err = vault.read(&r2).unwrap_err();
        assert_eq!(
            corrupt_err.i18n_key.as_deref(),
            Some("credentials.masterKeyCorrupt")
        );
    }

    #[test]
    fn validates_env_var_names_and_provider_urls() {
        assert!(is_valid_env_var_name(Some("DEEPSEEK_API_KEY")));
        assert!(is_valid_env_var_name(Some("DEEPSEEK_API_KEY_2")));
        assert!(is_valid_env_var_name(Some("COLLATE_CUSTOM_TOKEN")));
        assert!(!is_valid_env_var_name(Some("AWS_SECRET_ACCESS_KEY")));
        assert!(!is_valid_env_var_name(Some("PATH")));

        assert!(validate_provider_endpoint("https://api.deepseek.com").is_ok());
        assert!(validate_provider_endpoint("http://127.0.0.1:11434/v1").is_ok());
        assert!(validate_provider_endpoint("http://example.com/v1").is_err());
        assert!(validate_provider_endpoint("https://user:pass@api.deepseek.com").is_err());
    }

    #[tokio::test]
    async fn profile_credential_service_end_to_end() {
        let dir = tempdir().unwrap();
        let core = CoreHandle::open(&dir.path().join("collate.db")).unwrap();
        let svc = ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(dir.path().join("secrets")),
        );

        let saved = svc
            .save(json!({
                "name": "DeepSeek",
                "config": {
                    "provider": "deepseek",
                    "baseUrl": "https://api.deepseek.com",
                    "model": "deepseek-chat",
                    "authMode": "stored",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 30,
                    "timeoutSeconds": 60,
                    "exclusions": [],
                    "thinking": "default"
                },
                "apiKey": "sk-live-secret-9876543210"
            }))
            .await
            .unwrap();
        let profile_id = saved["id"].as_str().unwrap().to_string();
        assert!(!profile_id.is_empty());
        assert!(saved.get("secretRef").is_none());

        let listed = svc.list().await.unwrap();
        let listed_profile = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == saved["id"])
            .unwrap();
        assert_eq!(listed_profile["hasKey"], json!(true));
        assert_eq!(listed_profile["keyStatus"], json!("ok"));
        assert_eq!(listed_profile["keyHint"], json!("sk-••••3210"));
        assert!(listed_profile.get("secretRef").is_none());

        // 同源解析成功，跨源解析应被拒绝（防 SSRF / 凭据外泄）
        let key = svc
            .resolve_key(
                &profile_id,
                Some(&ResolveKeyOverride {
                    expected_auth_mode: None,
                    expected_env_var: None,
                    expected_base_url: Some("https://api.deepseek.com/v1".to_string()),
                }),
            )
            .await
            .unwrap();
        assert_eq!(key, "sk-live-secret-9876543210");

        let cross = svc
            .resolve_key(
                &profile_id,
                Some(&ResolveKeyOverride {
                    expected_auth_mode: None,
                    expected_env_var: None,
                    expected_base_url: Some("https://evil.example.com".to_string()),
                }),
            )
            .await;
        assert_eq!(cross.unwrap_err().code, "FORBIDDEN_IPC");

        // 未保存 profile（空 id）绝不可通过 override 直接解析环境变量 Key
        let unsaved_env = svc
            .resolve_key(
                "",
                Some(&ResolveKeyOverride {
                    expected_auth_mode: Some("env".to_string()),
                    expected_env_var: Some("OPENAI_API_KEY".to_string()),
                    expected_base_url: Some("https://evil.example.com/v1".to_string()),
                }),
            )
            .await;
        let unsaved_err = unsaved_env.unwrap_err();
        assert_eq!(unsaved_err.code, "FORBIDDEN_IPC");
        assert_eq!(
            unsaved_err.i18n_key.as_deref(),
            Some("profiles.envFetchRequiresSaved")
        );

        // 同源修改路径（不重输 Key）应允许保存且保留原 Key
        let mut same_origin_cfg = json!({
            "provider": "deepseek",
            "baseUrl": "https://api.deepseek.com/v1",
            "model": "deepseek-chat",
            "authMode": "stored",
            "maxInputBytes": 200000,
            "maxOutputTokens": 4096,
            "maxToolCalls": 30,
            "timeoutSeconds": 60,
            "exclusions": [],
            "thinking": "default"
        });
        svc.save(json!({
            "id": profile_id,
            "name": "DeepSeek",
            "config": same_origin_cfg
        }))
        .await
        .unwrap();
        assert_eq!(
            svc.resolve_key(&profile_id, None).await.unwrap(),
            "sk-live-secret-9876543210"
        );

        // 跨源修改 baseUrl 且未重输 Key 必须被拒绝，防止旧 Key 外发到新主机
        same_origin_cfg["baseUrl"] = json!("https://attacker.example.com/v1");
        let rekey_err = svc
            .save(json!({
                "id": profile_id,
                "name": "DeepSeek",
                "config": same_origin_cfg
            }))
            .await
            .unwrap_err();
        assert_eq!(rekey_err.code, "INVALID_ARGUMENT");
        assert_eq!(
            rekey_err.i18n_key.as_deref(),
            Some("profiles.rekeyRequiredOnOriginChange")
        );

        // 绕过检查：先切 authMode=none 同时改新域名，再切回 stored，旧 Key 必须已被撤销而非复用
        same_origin_cfg["authMode"] = json!("none");
        svc.save(json!({
            "id": profile_id,
            "name": "DeepSeek",
            "config": same_origin_cfg
        }))
        .await
        .unwrap();
        same_origin_cfg["authMode"] = json!("stored");
        svc.save(json!({
            "id": profile_id,
            "name": "DeepSeek",
            "config": same_origin_cfg
        }))
        .await
        .unwrap();
        assert_eq!(svc.resolve_key(&profile_id, None).await.unwrap(), "");

        // 跨源提供新 Key 允许保存并切换为新密文
        svc.save(json!({
            "id": profile_id,
            "name": "DeepSeek",
            "config": same_origin_cfg,
            "apiKey": "sk-new-origin-key-112233"
        }))
        .await
        .unwrap();
        assert_eq!(
            svc.resolve_key(&profile_id, None).await.unwrap(),
            "sk-new-origin-key-112233"
        );

        // 停用后删除对应密文
        svc.disable(&profile_id).await.unwrap();
        let list = svc.list().await.unwrap();
        assert!(list.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn env_profile_origin_change_requires_confirmation() {
        let dir = tempdir().unwrap();
        let core = CoreHandle::open(&dir.path().join("collate.db")).unwrap();
        let svc = ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(dir.path().join("secrets")),
        );

        let base_cfg = |base_url: &str, env_var: &str| {
            json!({
                "provider": "compatible",
                "baseUrl": base_url,
                "model": "gpt-4o",
                "authMode": "env",
                "envVar": env_var,
                "maxInputBytes": 200000,
                "maxOutputTokens": 4096,
                "maxToolCalls": 30,
                "timeoutSeconds": 60,
                "exclusions": [],
                "thinking": "default"
            })
        };

        let saved = svc
            .save(json!({
                "name": "OpenAI Env",
                "config": base_cfg("https://api.openai.com/v1", "OPENAI_API_KEY")
            }))
            .await
            .unwrap();
        let pid = saved["id"].as_str().unwrap().to_string();

        // 同源改路径可直接保存
        svc.save(json!({
            "id": pid,
            "name": "OpenAI Env",
            "config": base_cfg("https://api.openai.com/v2", "OPENAI_API_KEY")
        }))
        .await
        .unwrap();

        // 跨源修改域名且仍沿用原 envVar 且未确认，必须拒绝
        let err = svc
            .save(json!({
                "id": pid,
                "name": "OpenAI Env",
                "config": base_cfg("https://proxy.example.com/v1", "OPENAI_API_KEY")
            }))
            .await
            .unwrap_err();
        assert_eq!(err.code, "INVALID_ARGUMENT");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("profiles.envOriginChangeConfirmRequired")
        );

        // 显式确认后允许保存
        svc.save(json!({
            "id": pid,
            "name": "OpenAI Env",
            "config": base_cfg("https://proxy.example.com/v1", "OPENAI_API_KEY"),
            "confirmOriginChange": true
        }))
        .await
        .unwrap();

        // 跨源且同时更换为新 envVar 无需额外确认
        svc.save(json!({
            "id": pid,
            "name": "OpenAI Env",
            "config": base_cfg("https://api.deepseek.com/v1", "DEEPSEEK_API_KEY")
        }))
        .await
        .unwrap();
    }
}
