use super::*;

#[test]
fn only_a_hardware_fallback_retries_and_only_real_hardware_replaces_it() {
    let mut r = Renderer::new(Backend::Software).unwrap();
    let original = r.dev();
    let requests = Cell::new(0);
    // Keep all the devices off screen. Only the adapter answers change.
    let try_adapter = |r: &Renderer, software: Option<bool>| {
        r.retry_hardware_with(|| {
            requests.set(requests.get() + 1);
            let Some(software) = software else {
                return Err(lost());
            };
            let mut dev = DeviceState::create(&r.factory, Backend::Software, false)?.0;
            dev.software = software;
            Ok(dev)
        })
    };
    // A picture test requested software on purpose.
    assert!(!try_adapter(&r, Some(false)).unwrap());
    assert_eq!(requests.get(), 0);

    r.requested = Backend::Hardware;
    assert!(try_adapter(&r, None).is_err());
    assert!(!try_adapter(&r, Some(true)).unwrap());
    assert!(Rc::ptr_eq(&original, &r.dev()));
    assert!(!original.is_lost());
    assert_eq!(r.generation(), 0);

    assert!(try_adapter(&r, Some(false)).unwrap());
    assert!(original.is_lost());
    assert!(!r.device_lost());
    assert_eq!(r.backend(), Backend::Hardware);
    assert_eq!(r.generation(), 1);
    assert!(!try_adapter(&r, Some(false)).unwrap());
    assert_eq!(requests.get(), 3);
}
