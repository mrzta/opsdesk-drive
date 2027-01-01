//! Signing in a new device with a QR code, without the password. See `drive_core::device_link` for why the
//! server cannot listen in.

use std::sync::{Arc, Mutex};

use drive_core::{
    decode_b64, derive_account_id, encode_b64, generate_pq_keypair, open_for_device, seal_for_device, DeviceLinkCode, DeviceLinkSecret,
    PqPublicKey, PqSecretKey,
};
use reqwest::{blocking::Client, StatusCode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    check_response, http_builder, two_step::challenge_split, unlock_vault_with_kek, validate_server_url, AuthSessionInfo, DriveClient, DriveError, KeyStoreDto,
    VaultAuthMode,
};

/// A code that a device shows.
#[derive(Clone, uniffi::Record)]
pub struct DeviceLinkOffer {
    /// For the QR code. Not a link, as whatever opens one would get to know the secret in the code. Only the app
    /// reads it, with [`read_device_link`].
    pub text: String,
    pub code: String,
    pub good_for_seconds: u32,
}

/// What the app has scanned.
#[derive(Clone, PartialEq, Eq, Debug, uniffi::Record)]
pub struct ScannedDeviceLink {
    /// The address, as in the field of the sign-in page.
    pub server: String,
    pub code: String,
    /// Whether a device that is signed in shows it, for one that is new. Otherwise it is the other way round.
    pub is_offer: bool,
}

/// What the new device gets.
#[derive(Clone, PartialEq, Eq, Debug, uniffi::Record)]
pub struct LinkedAccount {
    pub session: AuthSessionInfo,
    /// As the other device knows it.
    pub username: String,
}

#[derive(Serialize)]
struct AskDto {
    id: Option<Uuid>,
    public_key_b64: String,
    proof_b64: String,
}

#[derive(Deserialize)]
struct AskedDto {
    id: Uuid,
    collect_with: String,
    good_for_seconds: u32,
}

#[derive(Deserialize)]
struct OfferedDto {
    id: Uuid,
    good_for_seconds: u32,
}

#[derive(Deserialize)]
struct LookDto {
    public_key_b64: Option<String>,
    proof_b64: Option<String>,
}

#[derive(Serialize)]
struct AnswerDto {
    sealed_b64: String,
    public_key_b64: String,
    auth_key_b64: String,
}

#[derive(Deserialize)]
struct CollectedDto {
    session_token: String,
    expires_at: i64,
    sealed_b64: String,
    keystore: KeyStoreDto,
    account_id: String,
}

/// Also tells somebody who uses another camera app what this is.
const TEXT_START: &str = "OpsDesk Drive sign-in, scan it in the app:";

fn wrong_code() -> DriveError {
    DriveError::InvalidArgument { message: "this is not a code for signing in a device; scan it again".to_string() }
}

fn too_old() -> DriveError {
    DriveError::InvalidArgument { message: "this server is too old for signing in with a code; update it first".to_string() }
}

fn read(code: &str) -> Result<DeviceLinkCode, DriveError> {
    DeviceLinkCode::read(code.trim()).ok_or_else(wrong_code)
}

fn offer(base_url: &str, code: &DeviceLinkCode, good_for_seconds: u32) -> DeviceLinkOffer {
    let code = code.encode();
    // A camera app that shows an address as a link gets nothing to open from this.
    let server = base_url.strip_prefix("https://").unwrap_or(base_url);
    DeviceLinkOffer { text: format!("{TEXT_START} {server} {code}"), code, good_for_seconds }
}

/// What the QR code of another device says. Fails for any other one.
#[uniffi::export]
pub fn read_device_link(text: String) -> Result<ScannedDeviceLink, DriveError> {
    let rest = text.strip_prefix(TEXT_START).and_then(|rest| rest.strip_prefix(' ')).ok_or_else(wrong_code)?;
    let (server, code) = rest.split_once(' ').ok_or_else(wrong_code)?;
    let address = if server.contains("://") { server.to_string() } else { format!("https://{server}") };
    // Written in the one way that such a code has, so that the address is the one that people see.
    // And nothing hides in front of it: "drive.example.com@elsewhere.net" is elsewhere.
    if address.contains('@') || validate_server_url(&address).map_err(|_| wrong_code())?.base_url != address {
        return Err(wrong_code());
    }
    Ok(ScannedDeviceLink { server: server.into(), code: code.into(), is_offer: read(code)?.is_offer })
}

#[uniffi::export]
impl DriveClient {
    /// For the signed-in device that shows a code: a new device scans it and asks.
    pub fn offer_device_link(&self) -> Result<DeviceLinkOffer, DriveError> {
        let url = format!("{}/api/v1/device-links/offer", self.base_url);
        let response = self.with_auth(self.http.post(&url)).send()?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(too_old());
        }
        let offered: OfferedDto = check_response(response)?.json()?;
        Ok(offer(&self.base_url, &DeviceLinkSecret::new().offering(offered.id), offered.good_for_seconds))
    }

    /// The digits that the new device shows too, once one has asked with this code. `None` until then. A device
    /// that has not seen the code is an error, as somebody is trying something.
    pub fn device_link_digits(&self, code: String) -> Result<Option<String>, DriveError> {
        let code = read(&code)?;
        Ok(self.asking_device(&code)?.map(|key| code.digits(&key)))
    }

    /// Lets the new device in, which then sees everything that this one does. `digits` are those that were
    /// shown and compared, so that nobody else can slip in after that. `username` is the one of this account.
    /// The server checks the `password`, as whoever is let in sees everything.
    pub fn approve_device_link(
        &self,
        code: String,
        digits: String,
        username: String,
        password: String,
    ) -> Result<(), DriveError> {
        let code = read(&code)?;
        let VaultAuthMode::SessionKek(kek) = &self.auth_mode else {
            return Err(DriveError::InvalidArgument { message: "sign in with an account first".to_string() });
        };
        // That this device still can open the vault, or the new one would get a key that does not fit.
        self.fetch_and_unlock_vault()?;
        let key = self.asking_device(&code)?.filter(|key| code.digits(key) == digits);
        let key = key.ok_or_else(|| DriveError::Integrity {
            message: "another device is asking now; start again with a new code".to_string(),
        })?;
        let (split, _) = challenge_split(&self.http, &validate_server_url(&self.base_url)?, username.trim(), &password)?;
        let answer = AnswerDto {
            sealed_b64: encode_b64(&seal_for_device(&code, &key, kek, username.trim())?),
            public_key_b64: encode_b64(&key.to_bytes()),
            auth_key_b64: encode_b64(split.auth_key.as_bytes()),
        };
        check_response(self.with_auth(self.http.put(self.device_link_url(&code))).json(&answer).send()?)?;
        Ok(())
    }

    /// Says no to the new device, stops offering, or takes a yes back. [`DriveError::NotFound`] if the device is in
    /// already: then it is in the list of devices.
    pub fn refuse_device_link(&self, code: String) -> Result<(), DriveError> {
        let url = self.device_link_url(&read(&code)?);
        check_response(self.with_auth(self.http.delete(url)).send()?)?;
        Ok(())
    }
}

impl DriveClient {
    fn device_link_url(&self, code: &DeviceLinkCode) -> String {
        format!("{}/api/v1/device-links/{}", self.base_url, code.id)
    }

    fn asking_device(&self, code: &DeviceLinkCode) -> Result<Option<PqPublicKey>, DriveError> {
        let asked: LookDto = check_response(self.with_auth(self.http.get(self.device_link_url(code))).send()?)?.json()?;
        let Some(key) = asked.public_key_b64 else { return Ok(None) };
        let key = PqPublicKey::from_bytes(&decode_b64(&key)?)?;
        if !code.is_from(&key, &decode_b64(&asked.proof_b64.unwrap_or_default())?) {
            return Err(DriveError::Integrity {
                message: "the device that is asking has not seen this code, so it was not let in".to_string(),
            });
        }
        Ok(Some(key))
    }
}

/// The new device, while it waits to be let in.
#[derive(uniffi::Object)]
pub struct NewDeviceLink {
    base_url: String,
    http: Client,
    code: DeviceLinkCode,
    collect_with: String,
    secret: PqSecretKey,
    digits: String,
    shown: Option<DeviceLinkOffer>,
    good_for_seconds: u32,
    /// The answer is only given out once.
    collected: Mutex<Option<LinkedAccount>>,
}

#[uniffi::export]
impl NewDeviceLink {
    /// Asks the server at `server_url`. Without a `code`, [`Self::shown`] has one for the signed-in device to
    /// scan. With one, which was scanned from it, that device now shows the digits.
    #[uniffi::constructor]
    pub fn ask(server_url: String, code: Option<String>) -> Result<Arc<Self>, DriveError> {
        let server = validate_server_url(&server_url)?;
        let scanned = code.as_deref().map(read).transpose()?;
        if scanned.as_ref().is_some_and(|code| !code.is_offer) {
            return Err(DriveError::InvalidArgument {
                message: "this code is for a device that is signed in already".to_string(),
            });
        }
        let http = http_builder(&server).build()?;
        let keys = generate_pq_keypair();
        let own = DeviceLinkSecret::new();
        let proof = scanned.as_ref().map_or_else(|| own.proof(&keys.public), |code| code.proof(&keys.public));
        let request = AskDto {
            id: scanned.as_ref().map(|code| code.id),
            public_key_b64: encode_b64(&keys.public.to_bytes()),
            proof_b64: encode_b64(&proof),
        };
        let response = http.post(format!("{}/api/v1/device-links", server.base_url)).json(&request).send()?;
        // An older server does not know this address, and says so in a way that explains nothing.
        if scanned.is_none() && [StatusCode::NOT_FOUND, StatusCode::UNAUTHORIZED].contains(&response.status()) {
            return Err(too_old());
        }
        let asked: AskedDto = check_response(response)?.json()?;
        if scanned.as_ref().is_some_and(|code| code.id != asked.id) {
            return Err(DriveError::Integrity { message: "the server answered about another code".to_string() });
        }
        let (code, shown) = match scanned {
            Some(code) => (code, None),
            None => {
                let code = own.asking(asked.id, &keys.public);
                let shown = offer(&server.base_url, &code, asked.good_for_seconds);
                (code, Some(shown))
            }
        };
        Ok(Arc::new(Self {
            digits: code.digits(&keys.public),
            base_url: server.base_url,
            http,
            code,
            collect_with: asked.collect_with,
            secret: keys.secret,
            shown,
            good_for_seconds: asked.good_for_seconds,
            collected: Mutex::default(),
        }))
    }

    /// The code to show, if this device does.
    pub fn shown(&self) -> Option<DeviceLinkOffer> {
        self.shown.clone()
    }

    pub fn digits(&self) -> String {
        self.digits.clone()
    }

    pub fn good_for_seconds(&self) -> u32 {
        self.good_for_seconds
    }

    /// The session, once the other device has said yes. `None` until then: ask again after two seconds.
    /// [`DriveError::NotFound`] when it said no, or the time is over.
    ///
    /// The app then asks "Sign in as NAME on SERVER?" before it keeps anything, as the code may have been made by
    /// somebody who wants this device to store its files with them. After a no, [`Self::turn_down`].
    pub fn collect(&self) -> Result<Option<LinkedAccount>, DriveError> {
        let mut collected = self.collected.lock().unwrap_or_else(|broken| broken.into_inner());
        if collected.is_some() {
            return Ok(collected.clone());
        }
        let url = format!("{}/api/v1/device-links/{}/collect", self.base_url, self.code.id);
        let body = serde_json::json!({ "collect_with": self.collect_with });
        let response = check_response(self.http.post(url).json(&body).send()?)?;
        if response.status() == StatusCode::ACCEPTED {
            return Ok(None);
        }
        let answer: CollectedDto = response.json()?;
        let opened = decode_b64(&answer.sealed_b64).map_err(DriveError::from).and_then(|sealed| {
            let (kek, username) = open_for_device(&self.code, &self.secret, &sealed)?;
            // Before anything is kept: does this key really open what the server gave along?
            unlock_vault_with_kek(&answer.keystore, &kek)?;
            // And is the name that the app is about to show the one of this account?
            if derive_account_id(&username) != answer.account_id {
                return Err(DriveError::Integrity {
                    message: "this code was answered by somebody else; start again with a new one".to_string(),
                });
            }
            Ok((kek, username))
        });
        let (kek, username) = opened.inspect_err(|_| self.sign_out(&answer.session_token))?;
        *collected = Some(LinkedAccount {
            session: AuthSessionInfo {
                session_token: answer.session_token,
                kek_b64: encode_b64(kek.as_bytes()),
                expires_at: answer.expires_at,
            },
            username,
        });
        Ok(collected.clone())
    }

    /// This device does not want the account after all. Without this, it would stay in the list of devices.
    pub fn turn_down(&self) {
        if let Some(linked) = self.collected.lock().unwrap_or_else(|broken| broken.into_inner()).take() {
            self.sign_out(&linked.session.session_token);
        }
    }
}

impl NewDeviceLink {
    /// As well as it goes: otherwise the session ends by itself.
    fn sign_out(&self, session_token: &str) {
        let _ = self.http.post(format!("{}/api/v1/auth/logout", self.base_url)).bearer_auth(session_token).send();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_app_reads_what_is_in_the_picture() {
        let code = DeviceLinkSecret::new().offering(Uuid::new_v4());
        let shown = offer("https://drive.example.com:9443", &code, 300);
        assert!(!shown.text.contains("://"), "nothing to open");
        let scanned = read_device_link(shown.text.clone()).unwrap();
        assert_eq!((scanned.server.as_str(), scanned.is_offer), ("drive.example.com:9443", true));
        assert_eq!(scanned.code, code.encode());
        let asks = offer("https://drive.example.com", &DeviceLinkSecret::new().asking(Uuid::new_v4(), &generate_pq_keypair().public), 300);
        assert!(!read_device_link(asks.text).unwrap().is_offer);
        for wrong in [
            String::new(),
            shown.code.clone(),
            format!("https://drive.example.com/link#{}", shown.code),
            format!("opsdeskdrive://link?server=drive.example.com#{}", shown.code),
            format!("{} and more", shown.text),
            shown.text.replace("drive.example.com:9443 ", ""),
            shown.text.replace("drive.example.com:9443", "user:pass@drive.example.com"),
        ] {
            assert!(read_device_link(wrong.clone()).is_err(), "{wrong}");
        }
    }
}
