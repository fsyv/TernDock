//! Diagnose a failed, user-selected LAN route. Network.framework can report
//! local network denial where a BSD socket only sees an unreachable host.
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use std::{
    ffi::{CString, c_char, c_void},
    net::SocketAddrV4,
    ptr::NonNull,
    sync::mpsc,
    time::Duration,
};

type Object = *mut c_void;

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    static _nw_parameters_configure_protocol_disable: *const c_void;
    static _nw_parameters_configure_protocol_default_configuration: *const c_void;
    fn nw_endpoint_create_host(hostname: *const c_char, port: *const c_char) -> Object;
    fn nw_parameters_create_secure_udp(dtls: *const c_void, udp: *const c_void) -> Object;
    fn nw_connection_create(endpoint: Object, parameters: Object) -> Object;
    fn nw_connection_set_queue(connection: Object, queue: Object);
    fn nw_connection_set_state_changed_handler(connection: Object, handler: *const c_void);
    fn nw_connection_start(connection: Object);
    fn nw_connection_copy_current_path(connection: Object) -> Object;
    fn nw_connection_cancel(connection: Object);
    fn nw_path_get_unsatisfied_reason(path: Object) -> u32;
    fn nw_release(object: Object);
}

// Each create/copy result owns one reference, including on early returns.
struct Owned(NonNull<c_void>);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: Only non-null retained Network.framework objects enter Owned.
        unsafe { nw_release(self.0.as_ptr()) }
    }
}

/// Call on a worker after a real connection timeout, never as a permission
/// preflight. None means there is no reliable result; preserve the transport
/// error in that case. This diagnostic sends no UDP data.
pub fn denied(target: SocketAddrV4) -> Option<bool> {
    if !target.ip().is_private() || target.port() == 0 {
        return None;
    }
    // Numeric IPv4 and port create an address endpoint with no DNS resolution.
    let host = CString::new(target.ip().to_string()).ok()?;
    let port = CString::new(target.port().to_string()).ok()?;
    let queue = DispatchQueue::new("app.terndock.local-network", None);
    let (tx, rx) = mpsc::sync_channel(1);
    let notify = RcBlock::new(move |state: u32, _: Object| {
        // waiting, ready or failed. The block owns only the sender and never
        // dereferences a connection that may already have been cancelled.
        if matches!(state, 1 | 3 | 4) {
            let _ = tx.try_send(());
        }
    });
    // SAFETY: C strings, queue and block all outlive start and cancellation.
    // The framework copies its state block and retains the dispatch queue.
    // The supplied configuration blocks select plain UDP, without a handshake.
    unsafe {
        let endpoint = Owned(NonNull::new(nw_endpoint_create_host(
            host.as_ptr(),
            port.as_ptr(),
        ))?);
        let parameters = Owned(NonNull::new(nw_parameters_create_secure_udp(
            _nw_parameters_configure_protocol_disable,
            _nw_parameters_configure_protocol_default_configuration,
        ))?);
        let connection = Owned(NonNull::new(nw_connection_create(
            endpoint.0.as_ptr(),
            parameters.0.as_ptr(),
        ))?);
        let ptr = connection.0.as_ptr();
        nw_connection_set_queue(ptr, DispatchRetained::as_ptr(&queue).as_ptr().cast());
        nw_connection_set_state_changed_handler(ptr, RcBlock::as_ptr(&notify).cast());
        nw_connection_start(ptr);
        let _ = rx.recv_timeout(Duration::from_millis(350));
        let path = NonNull::new(nw_connection_copy_current_path(ptr));
        nw_connection_cancel(ptr);
        let path = Owned(path?);
        // nw_path_unsatisfied_reason_local_network_denied. Other policy or
        // routing errors must never be presented as permission decisions.
        Some(nw_path_get_unsatisfied_reason(path.0.as_ptr()) == 3)
    }
}
