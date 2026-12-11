#[cfg(target_os = "macos")]
use apple_native_keyring_store::keychain::Store;
#[cfg(target_os = "windows")]
use windows_native_keyring_store::Store;
#[cfg(target_os = "linux")]
use zbus_secret_service_keyring_store::Store;

/// Use the OS store with the same service and account mapping as earlier releases.
pub fn init() -> keyring::Result<()> {
    keyring::set_default_store(Store::new()?);
    Ok(())
}
