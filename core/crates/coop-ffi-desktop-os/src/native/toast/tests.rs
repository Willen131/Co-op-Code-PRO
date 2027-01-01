use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn count(counter: &Arc<AtomicUsize>) -> Callback {
    let counter = counter.clone();
    Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })
}

#[test]
fn winrt_xml_and_com_dispatch_are_bounded_and_one_shot() -> Result<()> {
    let opened = Arc::new(AtomicUsize::new(0));
    let failures = Arc::new(AtomicUsize::new(0));
    let stage = |tag: u64, ticket: u128| -> Result<Option<Pending>> {
        let input = ThreadToast {
            tag: format!("{tag:016x}"),
            title: "A < B & C".into(),
            source: "SSH \"example\"".into(),
            body: "\0</text><action/>\u{ffff}".into(),
            open_label: "打开'会话'".into(),
        };
        // Exercise real WinRT parsing and event hookup without posting a system notification.
        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(input.xml(ticket, "file:///C:/a&b.png")))?;
        let toast = ToastNotification::CreateToastNotification(&xml)?;
        attach_handlers(&toast, ticket)?;
        register(Pending {
            tag: input.tag,
            ticket,
            activated: count(&opened),
            failed: count(&failures),
            state: Delivery::Sending,
            _notification: toast,
        })
    };

    let factory: IClassFactory = Factory.into();
    // SAFETY: create a non-aggregated instance through our local class factory.
    let handler: INotificationActivationCallback = unsafe { factory.CreateInstance(None)? };
    let deliver = |app_id: &str, arguments: &str| {
        // SAFETY: the HSTRING arguments own the UTF-16 buffers throughout Activate.
        unsafe { handler.Activate(&HSTRING::from(app_id), &HSTRING::from(arguments), &[]) }
    };
    assert!(stage(1, 1)?.is_none());
    confirm(1)?;
    assert_eq!(stage(1, 2)?.map(|item| item.ticket), Some(1));
    confirm(2)?;
    assert!(deliver("other.app", &format!("{:032x}", 2)).is_err());
    assert!(deliver(APP_ID, "javascript:alert(1)").is_err());
    deliver(APP_ID, &format!("{:032x}", 1))?;
    failed(1)?;
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    deliver(APP_ID, &format!("{:032x}", 2))?;
    activate(2)?;
    failed(2)?;
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    assert_eq!(failures.load(Ordering::SeqCst), 0);

    assert!(stage(2, 3)?.is_none());
    failed(3)?;
    assert!(confirm(3).is_err());
    assert!(take(|item| item.ticket == 3)?.is_some());
    assert_eq!(failures.load(Ordering::SeqCst), 0);
    assert!(stage(2, 4)?.is_none());
    confirm(4)?;
    failed(4)?;
    failed(4)?;
    activate(4)?;
    assert_eq!(failures.load(Ordering::SeqCst), 1);

    assert!(stage(3, 5)?.is_none());
    confirm(5)?;
    let tag = "0000000000000003";
    assert!(dismiss_registered(tag, |_| Err(E_FAIL.into())).is_err());
    activate(5)?;
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    let mut removals = Vec::new();
    for _ in 0..2 {
        dismiss_registered(tag, |key| {
            removals.push(key.to_owned());
            Ok(())
        })?;
    }
    assert_eq!(removals, [tag, tag]);

    for index in 0..MAX_ACTIVE {
        assert!(stage(index as u64, 10 + index as u128)?.is_none());
    }
    assert_eq!(
        stage(MAX_ACTIVE as u64, 100)?.map(|item| item.ticket),
        Some(10)
    );
    activate(10)?;
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    let pending = std::mem::take(&mut *ACTIVE.lock().map_err(|_| E_FAIL)?);
    assert_eq!(pending.len(), MAX_ACTIVE);
    Ok(())
}
