//! Persistent notifications use COM activation even after the transient banner disappears.
use crate::{APP_ID, DesktopOsError, ThreadToast};
use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::c_void,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::{Arc, Mutex},
};
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{
        NotificationSetting, ToastDismissalReason, ToastDismissedEventArgs, ToastFailedEventArgs,
        ToastNotification, ToastNotificationManager,
    },
    Win32::{
        Foundation::{CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_POINTER},
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoInitializeEx,
                CoRegisterClassObject, CoRevokeClassObject, CoUninitialize, IClassFactory,
                IClassFactory_Impl, REGCLS_MULTIPLEUSE,
            },
            Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW},
        },
        UI::Notifications::{
            INotificationActivationCallback, INotificationActivationCallback_Impl,
            NOTIFICATION_USER_INPUT_DATA,
        },
    },
    core::{
        BOOL, GUID, HSTRING, IInspectable, IUnknown, Interface, PCWSTR, Ref, Result, implement,
    },
};

const ACTIVATOR: GUID = GUID::from_u128(0x68966e96_f619_48b4_a32b_0769e7c4f01d);
const GROUP: &str = "threads";
const MAX_ACTIVE: usize = 64;
type Callback = Arc<dyn Fn() + Send + Sync>;

struct Pending {
    tag: String,
    ticket: u128,
    activated: Callback,
    failed: Callback,
    state: Delivery,
    // Retain the WinRT handlers, which capture only the ticket, never the sender.
    _notification: ToastNotification,
}

enum Delivery {
    Sending,
    Sent,
    FailedDuringShow,
}

static ACTIVE: Mutex<VecDeque<Pending>> = Mutex::new(VecDeque::new());

fn register(pending: Pending) -> Result<Option<Pending>> {
    let mut active = ACTIVE.lock().map_err(|_| E_FAIL)?;
    let previous = if let Some(i) = active.iter().position(|item| item.tag == pending.tag) {
        active.remove(i)
    } else if active.len() >= MAX_ACTIVE {
        active.pop_front()
    } else {
        None
    };
    active.push_back(pending);
    Ok(previous)
}

fn take(matches: impl Fn(&Pending) -> bool) -> Result<Option<Pending>> {
    let mut active = ACTIVE.lock().map_err(|_| E_FAIL)?;
    Ok(active
        .iter()
        .position(matches)
        .and_then(|i| active.remove(i)))
}

fn invoke(callback: &Callback) -> Result<()> {
    // A host callback must never unwind across a WinRT or COM ABI boundary.
    catch_unwind(AssertUnwindSafe(|| callback())).map_err(|_| E_FAIL.into())
}

fn activate(ticket: u128) -> Result<()> {
    if let Some(item) = take(|item| item.ticket == ticket)? {
        invoke(&item.activated)?;
    }
    Ok(())
}

fn failed(ticket: u128) -> Result<()> {
    let item = {
        let mut active = ACTIVE.lock().map_err(|_| E_FAIL)?;
        let Some(index) = active.iter().position(|item| item.ticket == ticket) else {
            return Ok(());
        };
        if !matches!(active[index].state, Delivery::Sent) {
            active[index].state = Delivery::FailedDuringShow;
            return Ok(());
        }
        active.remove(index)
    };
    if let Some(item) = item {
        invoke(&item.failed)?;
    }
    Ok(())
}

fn confirm(ticket: u128) -> Result<()> {
    let mut active = ACTIVE.lock().map_err(|_| E_FAIL)?;
    if let Some(item) = active.iter_mut().find(|item| item.ticket == ticket) {
        // A re-entrant failure belongs to the original IPC response, never both channels.
        if matches!(item.state, Delivery::FailedDuringShow) {
            return Err(E_FAIL.into());
        }
        item.state = Delivery::Sent;
    }
    Ok(())
}

#[implement(INotificationActivationCallback)]
struct Activator;

impl INotificationActivationCallback_Impl for Activator_Impl {
    fn Activate(
        &self,
        app_id: &PCWSTR,
        args: &PCWSTR,
        _: *const NOTIFICATION_USER_INPUT_DATA,
        _: u32,
    ) -> Result<()> {
        if app_id.is_null() || args.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: the marshalled LPCWSTR arguments are NUL-terminated for this invocation.
        let (app, args) = unsafe { (app_id.as_wide(), args.as_wide()) };
        if !app.iter().copied().eq(APP_ID.encode_utf16()) || args.len() != 32 {
            return Err(E_INVALIDARG.into());
        }
        let value = String::from_utf16(args).map_err(|_| E_INVALIDARG)?;
        if !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(E_INVALIDARG.into());
        }
        activate(u128::from_str_radix(&value, 16).map_err(|_| E_INVALIDARG)?)
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<'_, IUnknown>,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: COM supplies a writable interface slot and a borrowed IID.
        unsafe { out.write(std::ptr::null_mut()) };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let instance: INotificationActivationCallback = Activator.into();
        // SAFETY: QueryInterface transfers a new reference to the caller on success.
        unsafe { instance.query(iid, out).ok() }
    }

    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

thread_local! {
    static ICON: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Retain the host STA across WebView2 teardown and re-creation on restore from tray.
#[must_use]
pub struct ThreadToastSession {
    cookie: u32,
    // COM registration and apartment initialization must unwind on the creating thread.
    _apartment: PhantomData<Rc<()>>,
}

impl ThreadToastSession {
    pub fn start() -> super::Result<Self> {
        if ICON.with_borrow(Option::is_some) {
            return Err(DesktopOsError::NativeFailure(
                "toast session already running",
            ));
        }
        let icon = installed_icon().map_err(|_| DesktopOsError::NativeFailure("toast identity"))?;
        // SAFETY: S_OK and S_FALSE each own one matching CoUninitialize call.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|_| DesktopOsError::NativeFailure("toast apartment"))?;
        let factory: IClassFactory = Factory.into();
        // SAFETY: COM holds the registered factory until this apartment revokes it.
        let registered = unsafe {
            CoRegisterClassObject(
                &ACTIVATOR,
                &factory,
                CLSCTX_LOCAL_SERVER,
                REGCLS_MULTIPLEUSE,
            )
        };
        let Ok(cookie) = registered else {
            // SAFETY: registration failed before the RAII guard took ownership.
            unsafe { CoUninitialize() };
            return Err(DesktopOsError::NativeFailure("toast activator"));
        };
        ICON.set(Some(icon));
        Ok(Self {
            cookie,
            _apartment: PhantomData,
        })
    }
}

impl Drop for ThreadToastSession {
    fn drop(&mut self) {
        ICON.set(None);
        // SAFETY: this guard cannot move to another apartment.
        let _ = unsafe { CoRevokeClassObject(self.cookie) };
        let pending = ACTIVE.lock().map(|mut active| std::mem::take(&mut *active));
        if let Ok(items) = pending {
            for item in items {
                let _ = remove_history(&item.tag);
            }
        }
        // SAFETY: the owner STA has released its registered handlers.
        unsafe { CoUninitialize() };
    }
}

fn registration_value(name: &str) -> Result<String> {
    let key = HSTRING::from(format!(r"AppUserModelId\{APP_ID}"));
    let mut buffer = [0u16; 2_048];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: RegGetValueW bounds its write by the supplied byte length, including NUL.
    unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            &key,
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()?;
    }
    let len = buffer.iter().position(|&c| c == 0).ok_or(E_INVALIDARG)?;
    String::from_utf16(&buffer[..len]).map_err(|_| E_INVALIDARG.into())
}

fn installed_icon() -> Result<String> {
    if !registration_value("CustomActivator")?.eq_ignore_ascii_case(&format!("{{{ACTIVATOR:?}}}")) {
        return Err(E_FAIL.into());
    }
    // A portable copy must not borrow another installation's registration.
    let exe = std::env::current_exe().map_err(|_| E_FAIL)?;
    let icon = exe.with_file_name(r"resources\web\icon-192x192.png");
    let path = icon.to_str().ok_or(E_FAIL)?;
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if path.starts_with('\\')
        || !registration_value("IconUri")?.eq_ignore_ascii_case(path)
        || !icon.is_file()
    {
        return Err(E_FAIL.into());
    }
    let path = path
        .replace('\\', "/")
        .replace('%', "%25")
        .replace('#', "%23")
        .replace(' ', "%20");
    let uri = format!("file:///{path}");
    if uri.len() > 2_048 {
        return Err(E_FAIL.into());
    }
    Ok(uri)
}

fn remove_history(tag: &str) -> Result<()> {
    ToastNotificationManager::History()?.RemoveGroupedTagWithId(
        &HSTRING::from(tag),
        &HSTRING::from(GROUP),
        &HSTRING::from(APP_ID),
    )
}

fn dismiss_registered(tag: &str, remove: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    // Revoke activation first. Windows history can outlive a consumed ticket or a failed removal.
    take(|item| item.tag == tag)?;
    remove(tag)
}

pub(crate) fn dismiss(tag: &str) -> super::Result<()> {
    if ICON.with_borrow(Option::is_none) {
        return Ok(());
    }
    dismiss_registered(tag, remove_history)
        .map_err(|_| DesktopOsError::NativeFailure("notification removal"))
}

fn attach_handlers(toast: &ToastNotification, ticket: u128) -> Result<()> {
    toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
        move |_, _| activate(ticket),
    ))?;
    toast.Dismissed(&TypedEventHandler::<
        ToastNotification,
        ToastDismissedEventArgs,
    >::new(move |_, args| {
        // A timed-out banner can still be clicked in the notification center.
        if args.ok()?.Reason()? == ToastDismissalReason::UserCanceled {
            take(|item| item.ticket == ticket)?;
        }
        Ok(())
    }))?;
    toast.Failed(
        &TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(move |_, _| {
            failed(ticket)
        }),
    )?;
    Ok(())
}

fn show_registered(input: ThreadToast, activated: Callback, failed: Callback) -> Result<()> {
    let icon = ICON.with_borrow(Clone::clone).ok_or(E_FAIL)?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?;
    if notifier.Setting()? != NotificationSetting::Enabled {
        return Err(E_FAIL.into());
    }
    let ticket = GUID::new()?.to_u128();
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(input.xml(ticket, &icon)))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    toast.SetTag(&HSTRING::from(&input.tag))?;
    toast.SetGroup(&HSTRING::from(GROUP))?;
    attach_handlers(&toast, ticket)?;
    let previous = register(Pending {
        tag: input.tag.clone(),
        ticket,
        activated,
        failed,
        state: Delivery::Sending,
        _notification: toast.clone(),
    })?;
    // Never call out to COM with the registry locked. Show can re-enter an event handler.
    if let Some(item) = &previous
        && item.tag != input.tag
    {
        let _ = remove_history(&item.tag);
    }
    if let Err(error) = notifier.Show(&toast).and_then(|()| confirm(ticket)) {
        take(|item| item.ticket == ticket)?;
        if previous.is_some_and(|item| item.tag == input.tag) {
            let _ = remove_history(&input.tag);
        }
        return Err(error);
    }
    Ok(())
}

pub(crate) fn show(input: ThreadToast, activated: Callback, failed: Callback) -> super::Result<()> {
    show_registered(input, activated, failed)
        .map_err(|_| DesktopOsError::NativeFailure("Windows toast"))
}

#[cfg(test)]
mod tests;
