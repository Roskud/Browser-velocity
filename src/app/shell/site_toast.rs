//! A site's notification (the Notifications API) shown by Windows, as the
//! build on WebView2 shows it: a toast in the corner of the screen and in
//! the notification centre, with the site's name under the text. A click
//! on it brings the tab back.
//!
//! The browser is not a packaged app, so Windows learns its name for
//! toasts from `HKCU\Software\Classes\AppUserModelId\<APP_ID>`, written
//! before the first toast. Elsewhere, or when Windows refuses the toast,
//! the browser shows the notification in its own window.

// Only Windows shows the toasts; the rest is used by its part and the tests.
#![cfg_attr(not(windows), allow(dead_code))]

/// The name toasts are sent under; the notification centre groups them by it.
pub const APP_ID: &str = "Velocity.Browser";

/// The name Windows shows above the browser's toasts.
pub const DISPLAY_NAME: &str = "Velocity";

/// The toast's XML: title, text, and the site in the attribution line. The
/// texts are put in by the XML document's own nodes, never into this
/// string, so a page's text cannot change the toast's structure.
pub const SKELETON: &str = "<toast><visual><binding template=\"ToastGeneric\">\
<text></text><text></text><text placement=\"attribution\"></text>\
</binding></visual></toast>";

#[cfg(windows)]
mod imp {
    use super::{APP_ID, DISPLAY_NAME, SKELETON};
    use std::sync::OnceLock;
    use windows::core::{IInspectable, Interface, HSTRING};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

    /// Writes the browser's name for toasts, once a run.
    fn register() -> Result<(), String> {
        static DONE: OnceLock<Result<(), String>> = OnceLock::new();
        DONE.get_or_init(|| unsafe {
            let path = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
            let mut key = HKEY::default();
            let status = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &path,
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            );
            if status != ERROR_SUCCESS {
                return Err(format!("the toasts' name could not be written: {status:?}"));
            }
            let name: Vec<u8> = DISPLAY_NAME
                .encode_utf16()
                .chain(Some(0))
                .flat_map(u16::to_le_bytes)
                .collect();
            let status = RegSetValueExW(
                key,
                &HSTRING::from("DisplayName"),
                None,
                REG_SZ,
                Some(&name),
            );
            let _ = RegCloseKey(key);
            if status != ERROR_SUCCESS {
                return Err(format!("the toasts' name could not be written: {status:?}"));
            }
            Ok(())
        })
        .clone()
    }

    /// Hands the toast to Windows; `clicked` runs (on a thread of Windows')
    /// when the user clicks it. `tag` names it in the notification centre.
    pub fn show(
        tag: &str,
        site: &str,
        title: &str,
        body: &str,
        clicked: Box<dyn Fn() + Send + Sync>,
    ) -> Result<(), String> {
        register()?;
        let fail = |e: windows::core::Error| format!("Windows refused the toast: {e}");
        let xml = XmlDocument::new().map_err(fail)?;
        xml.LoadXml(&HSTRING::from(SKELETON)).map_err(fail)?;
        let texts = xml
            .GetElementsByTagName(&HSTRING::from("text"))
            .map_err(fail)?;
        for (index, text) in [title, body, site].into_iter().enumerate() {
            let node = texts.Item(index as u32).map_err(fail)?;
            let content = xml.CreateTextNode(&HSTRING::from(text)).map_err(fail)?;
            node.AppendChild(
                &content
                    .cast::<windows::Data::Xml::Dom::IXmlNode>()
                    .map_err(fail)?,
            )
            .map_err(fail)?;
        }
        let toast = ToastNotification::CreateToastNotification(&xml).map_err(fail)?;
        toast.SetTag(&HSTRING::from(tag)).map_err(fail)?;
        toast.SetGroup(&HSTRING::from("sites")).map_err(fail)?;
        toast
            .Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                move |_, _| {
                    clicked();
                    Ok(())
                },
            ))
            .map_err(fail)?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))
            .map_err(fail)?;
        notifier.Show(&toast).map_err(fail)
    }

    /// Is the toast `tag` in the notification centre? For the self-test.
    pub fn delivered(tag: &str) -> Result<bool, String> {
        let fail = |e: windows::core::Error| format!("the notification centre: {e}");
        let history = ToastNotificationManager::History().map_err(fail)?;
        let shown = history
            .GetHistoryWithId(&HSTRING::from(APP_ID))
            .map_err(fail)?;
        for toast in shown {
            if toast.Tag().map_err(fail)? == tag {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Takes the toast `tag` out of the notification centre.
    pub fn remove(tag: &str) -> Result<(), String> {
        let fail = |e: windows::core::Error| format!("the notification centre: {e}");
        ToastNotificationManager::History()
            .map_err(fail)?
            .RemoveGroupedTagWithId(
                &HSTRING::from(tag),
                &HSTRING::from("sites"),
                &HSTRING::from(APP_ID),
            )
            .map_err(fail)
    }
}

#[cfg(windows)]
pub use imp::{delivered, remove, show};

/// A new tag for a toast: unique within the run.
pub fn new_tag() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("site-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skeleton_has_a_place_for_title_text_and_site() {
        assert_eq!(SKELETON.matches("<text").count(), 3);
        assert!(SKELETON.contains("placement=\"attribution\""));
        // Nothing of a page's text is ever formatted into it.
        assert!(!SKELETON.contains('{'));
    }

    #[test]
    fn tags_differ() {
        assert_ne!(new_tag(), new_tag());
        assert!(new_tag().len() <= 16);
    }
}
