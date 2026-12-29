//! Ask the Windows notification service to perform the default action of one stored toast.
//! A sender can keep the destination entirely in the original toast's Activated handler.
use super::{database, decode, Note, EPOCH, SECOND};
use crate::sqlite::Db;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::core::*;
use windows::Win32::Foundation::{E_ACCESSDENIED, E_NOINTERFACE, E_NOTIMPL, S_OK};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_LOCAL_SERVER};

// NotificationController.dll, INotificationController (IUnknown). Undocumented, verified on Windows 11.
// The ten methods preceding ActivateNotification are unused. Never provide a button ID, reply or activation arguments.
const CONTROLLER: GUID = GUID::from_u128(0x1ffe4ffd_25b1_40b1_a1ea_ef633353bb4e);

#[interface("2537d644-8c2f-4449-b8b6-10928822630c")]
unsafe trait INotificationController: IUnknown {
    fn a(&self) -> HRESULT;
    fn b(&self) -> HRESULT;
    fn c(&self) -> HRESULT;
    fn d(&self) -> HRESULT;
    fn e(&self) -> HRESULT;
    fn f(&self) -> HRESULT;
    fn g(&self) -> HRESULT;
    fn h(&self) -> HRESULT;
    fn i(&self) -> HRESULT;
    fn j(&self) -> HRESULT;
    fn activate_notification(&self, group: PCWSTR, item: PCWSTR, data: *const core::ffi::c_void) -> HRESULT;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    Invoked,
    /// No dispatch. The sender's explicit URI or tray callback can still be used.
    Unavailable,
    /// Stale, cancelled, or the service may already have delivered the click. Never retry.
    Cancelled,
}

impl Note {
    fn addressable(&self) -> bool {
        self.id != 0 && !self.aumid.trim().is_empty() && !self.aumid.contains('\0')
    }

    fn same_record(&self, n: &Note) -> bool {
        self.id == n.id && self.aumid == n.aumid && self.at == n.at && self.title == n.title && self.body == n.body && self.link == n.link && self.source == n.source && self.asks == n.asks
    }

    /// The controller takes a pair of IDs. Even identical text from the same app is unambiguous.
    pub fn unique_in(&self, list: &[Note]) -> bool {
        let mut matching = list.iter().filter(|n| n.id == self.id && n.aumid == self.aumid);
        self.addressable() && matches!((matching.next(), matching.next()), (Some(n), None) if self.same_record(n))
    }

    /// A sender may replace or withdraw a toast before the next change reaches our UI.
    pub(super) fn current(&self, db: &Db, now: i64) -> Option<bool> {
        let rows = db.rows(c"SELECT n.Payload, h.PrimaryId, n.ArrivalTime, n.\"Group\", coalesce(n.ExpiryTime, 0) FROM Notification n JOIN NotificationHandler h ON h.RecordId = n.HandlerId WHERE n.Type = 'toast' AND n.Id = ?1", self.id.into())?;
        let [row] = rows.as_slice() else { return Some(false) };
        let [xml, sender, at, group, expiry] = row.as_slice() else { return None };
        let expires = expiry.parse::<i64>().ok()?;
        if sender != &self.aumid || expires != 0 && expires <= (now + EPOCH) * SECOND {
            return Some(false);
        }
        let n = decode(db, self.id, sender.clone(), at, xml, group, std::slice::from_ref(self));
        Some(self.same_record(&n))
    }
}

fn outcome(status: HRESULT) -> Activation {
    match status {
        S_OK => Activation::Invoked,
        E_NOINTERFACE | E_NOTIMPL | E_ACCESSDENIED => Activation::Unavailable,
        // A timeout, a disconnected server or an ambiguous status must never launch a second time.
        _ => Activation::Cancelled,
    }
}

/// Run only on a COM worker after an explicit click. No window, banner, or UI tree is needed.
/// The service removes the notification itself, so never dismiss it before dispatch.
pub fn activate(note: &Note, cancelled: &AtomicBool) -> Activation {
    if cancelled.load(Relaxed) || !note.addressable() {
        return Activation::Cancelled;
    }
    if note.asks {
        return Activation::Unavailable;
    }
    let controller: Result<INotificationController> = unsafe { CoCreateInstance(&CONTROLLER, None, CLSCTX_LOCAL_SERVER) };
    let Ok(controller) = controller else { return Activation::Unavailable };
    let group = HSTRING::from(&note.aumid);
    let item = HSTRING::from(note.id.to_string());
    // Drop the read handle before asking Windows to change the notification store.
    let current = database().and_then(|path| Db::open(&path)).and_then(|db| note.current(&db, crate::util::now()));
    if current != Some(true) || cancelled.load(Relaxed) {
        return Activation::Cancelled;
    }
    // The two strings live through the call. Null activation data selects the body, never a button.
    outcome(unsafe { controller.activate_notification(PCWSTR(group.as_ptr()), PCWSTR(item.as_ptr()), std::ptr::null()) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{E_FAIL, S_FALSE};

    #[test]
    fn ambiguous_dispatch_does_not_open_a_second_time() {
        assert_eq!(outcome(S_OK), Activation::Invoked);
        for hr in [E_ACCESSDENIED, E_NOINTERFACE, E_NOTIMPL] {
            assert_eq!(outcome(hr), Activation::Unavailable);
        }
        for hr in [E_FAIL, S_FALSE, HRESULT(0x800705b4u32 as i32)] {
            assert_eq!(outcome(hr), Activation::Cancelled);
        }
    }
}
