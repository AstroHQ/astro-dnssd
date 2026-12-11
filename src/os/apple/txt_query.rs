use super::browse::{hash_from_txt, BrowseError, Result};
use crate::ffi::apple as ffi;
use std::collections::HashMap;
use std::ffi::{c_void, CStr, CString};
use std::os::raw::c_char;
use std::ptr;
use std::time::Duration;

/// One change to the TXT record of a service that a [`TxtQuery`] follows
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxtChange {
    /// True for a text that mDNSResponder now has, false for one it dropped (it expired, or a newer one replaced it)
    pub added: bool,
    /// The text, read as `Service::txt_record` reads it
    pub txt: HashMap<String, String>,
    /// Index of the network interface it was heard on: mDNSResponder reports a record once for each
    pub interface_index: u32,
}

/// Builder for a [`TxtQuery`], allowing optionally specifying a domain and peer-to-peer interfaces with chaining
pub struct TxtQueryBuilder {
    name: String,
    regtype: String,
    domain: String,
    peer_to_peer: bool,
}

impl TxtQueryBuilder {
    /// Creates a query for the TXT record of the service `name` of type `regtype`, i.e. `_http._tcp`, in `local.`
    pub fn new(name: &str, regtype: &str) -> TxtQueryBuilder {
        TxtQueryBuilder {
            name: String::from(name),
            regtype: String::from(regtype),
            domain: String::from("local."),
            peer_to_peer: false,
        }
    }
    /// Queries in `domain` instead of `local.`, i.e. the domain a browser reported for the service
    pub fn with_domain(mut self, domain: &str) -> TxtQueryBuilder {
        self.domain = String::from(domain);
        self
    }
    /// Also queries over peer-to-peer interfaces such as AWDL, for a service a browser found with
    /// [`ServiceBrowserBuilder::with_peer_to_peer`](crate::ServiceBrowserBuilder::with_peer_to_peer). Off by default.
    ///
    /// Sets `kDNSServiceFlagsIncludeP2P | kDNSServiceFlagsIncludeAWDL`. Keeping AWDL active has a cost on Wi-Fi
    /// throughput/latency, so only enable it when needed.
    pub fn with_peer_to_peer(mut self, enabled: bool) -> TxtQueryBuilder {
        self.peer_to_peer = enabled;
        self
    }
    /// Starts the query
    pub fn start(self) -> Result<TxtQuery> {
        TxtQuery::start(self)
    }
    /// Long-lived, so a unicast (wide-area) domain keeps reporting changes too; multicast queries always do
    fn flags(&self) -> ffi::DNSServiceFlags {
        ffi::kDNSServiceFlagsLongLivedQuery | super::peer_to_peer_flags(self.peer_to_peer)
    }
}

/// What a [`TxtQuery`]'s callback heard and the query hasn't handed out yet
type Heard = Vec<Result<TxtChange>>;

/// Follows the TXT record of one service until dropped, through DNSServiceQueryRecord, which Apple's dns_sd.h advises
/// over DNSServiceResolve for this. mDNSResponder reports the text it has at once, then each change: a new text as
/// added, an old one as removed. Started with [`TxtQueryBuilder`]
pub struct TxtQuery {
    raw: ffi::DNSServiceRef,
    /// What the callback heard, from `Box::into_raw` so its address stays the same for the C API; freed in Drop
    heard: *mut Heard,
}

impl TxtQuery {
    /// Starts following the TXT record that `builder` names, on every interface
    fn start(builder: TxtQueryBuilder) -> Result<Self> {
        let full_name = full_name(&builder.name, &builder.regtype, &builder.domain)?;
        let flags = builder.flags();
        let heard = Box::into_raw(Box::new(Heard::new()));
        let mut raw: ffi::DNSServiceRef = ptr::null_mut();
        // SAFETY: the call copies `full_name`. `heard` stays valid until Drop, which first deallocates `raw`, after
        // which mDNSResponder calls the callback no more
        let r = unsafe {
            ffi::DNSServiceQueryRecord(
                &mut raw,
                flags,
                0,
                full_name.as_ptr(),
                ffi::kDNSServiceType_TXT as _,
                ffi::kDNSServiceClass_IN as _,
                Some(query_callback),
                heard as *mut c_void,
            )
        };
        if r != ffi::kDNSServiceErr_NoError {
            // SAFETY: from Box::into_raw above, and the failed call keeps no pointer to it
            drop(unsafe { Box::from_raw(heard) });
            return Err(BrowseError::ServiceError(r));
        }
        Ok(TxtQuery { raw, heard })
    }

    /// The changes heard within `timeout`, which may be none. An error means the query has stopped, i.e. because
    /// mDNSResponder ended it while the device slept: start a new one
    pub fn recv_timeout(&mut self, timeout: Duration) -> Result<Vec<TxtChange>> {
        // SAFETY: `raw` is valid until Drop
        let socket = unsafe { ffi::DNSServiceRefSockFD(self.raw) };
        if crate::non_blocking::socket_is_ready(socket, timeout)? {
            // SAFETY: as above; the callback runs inside this call, on this thread
            let r = unsafe { ffi::DNSServiceProcessResult(self.raw) };
            if r != ffi::kDNSServiceErr_NoError {
                return Err(BrowseError::ServiceError(r));
            }
        }
        // SAFETY: valid until Drop, and the callback, its only other user, has returned
        let heard = unsafe { &mut *self.heard };
        heard.drain(..).collect()
    }
}

impl Drop for TxtQuery {
    fn drop(&mut self) {
        // SAFETY: deallocating first stops the callbacks, then nothing else points at `heard`
        unsafe {
            ffi::DNSServiceRefDeallocate(self.raw);
            drop(Box::from_raw(self.heard));
        }
    }
}

// Safe to move to another thread, as ServiceBrowser: it is used by one thread at a time
unsafe impl Send for TxtQuery {}

/// The full DNS name of a service, with any dot or backslash in `name` escaped, as DNSServiceQueryRecord wants it
fn full_name(name: &str, regtype: &str, domain: &str) -> Result<CString> {
    let c_string = |s: &str| CString::new(s).map_err(|_| BrowseError::InvalidString);
    let (name, regtype, domain) = (c_string(name)?, c_string(regtype)?, c_string(domain)?);
    let mut buffer: Vec<c_char> = vec![0; ffi::kDNSServiceMaxDomainName as usize];
    // SAFETY: the buffer has the kDNSServiceMaxDomainName bytes that dns_sd.h asks for
    let r = unsafe {
        ffi::DNSServiceConstructFullName(
            buffer.as_mut_ptr(),
            name.as_ptr(),
            regtype.as_ptr(),
            domain.as_ptr(),
        )
    };
    if r != ffi::kDNSServiceErr_NoError {
        return Err(BrowseError::ServiceError(r));
    }
    // SAFETY: on success the buffer holds a C string
    Ok(unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_owned())
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn query_callback(
    _sd_ref: ffi::DNSServiceRef,
    flags: ffi::DNSServiceFlags,
    interface_index: u32,
    error_code: ffi::DNSServiceErrorType,
    _fullname: *const c_char,
    _rrtype: u16,
    _rrclass: u16,
    rdlen: u16,
    rdata: *const c_void,
    _ttl: u32,
    context: *mut c_void,
) {
    crate::os::apple::no_unwind("query_callback", || {
        // SAFETY: `context` is the TxtQuery's `heard`, valid while it can call us
        let heard = unsafe { &mut *(context as *mut Heard) };
        if error_code != ffi::kDNSServiceErr_NoError {
            heard.push(Err(BrowseError::ServiceError(error_code)));
            return;
        }
        let data: &[u8] = if rdata.is_null() {
            &[]
        } else {
            // SAFETY: mDNSResponder gives `rdlen` bytes at `rdata`, valid during the callback
            unsafe { std::slice::from_raw_parts(rdata as *const u8, rdlen as usize) }
        };
        let added = flags & ffi::kDNSServiceFlagsAdd != 0;
        heard.push(hash_from_txt(data).map(|txt| TxtChange {
            added,
            txt,
            interface_index,
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_is_long_lived_and_peer_to_peer_only_when_asked() {
        let p2p = ffi::kDNSServiceFlagsIncludeP2P | ffi::kDNSServiceFlagsIncludeAWDL;
        let default = TxtQueryBuilder::new("a", "_http._tcp").flags();
        assert_eq!(default, ffi::kDNSServiceFlagsLongLivedQuery);
        let with_p2p = TxtQueryBuilder::new("a", "_http._tcp")
            .with_peer_to_peer(true)
            .flags();
        assert_eq!(with_p2p, ffi::kDNSServiceFlagsLongLivedQuery | p2p);
    }

    #[test]
    fn a_dot_in_the_name_is_escaped() {
        let name = full_name("a.b", "_http._tcp", "local.").unwrap();
        assert_eq!(name.to_str().unwrap(), "a\\.b._http._tcp.local.");
    }

    /// Calls the callback as mDNSResponder would, with the TXT record `rdata`
    fn hear(heard: &mut Heard, flags: ffi::DNSServiceFlags, rdata: &[u8]) {
        unsafe {
            query_callback(
                ptr::null_mut(),
                flags,
                14,
                ffi::kDNSServiceErr_NoError,
                ptr::null(),
                ffi::kDNSServiceType_TXT as _,
                ffi::kDNSServiceClass_IN as _,
                rdata.len() as u16,
                rdata.as_ptr() as *const c_void,
                120,
                heard as *mut Heard as *mut c_void,
            )
        }
    }

    #[test]
    fn added_and_removed_texts_are_reported() {
        let mut heard = Heard::new();
        // A TXT record: each string is its length, then its bytes
        hear(&mut heard, ffi::kDNSServiceFlagsAdd as _, b"\x05k=new");
        hear(&mut heard, 0, b"\x05k=old");
        let text = |value: &str| HashMap::from([("k".to_owned(), value.to_owned())]);
        let heard: Vec<TxtChange> = heard.into_iter().map(|change| change.unwrap()).collect();
        assert_eq!(
            heard,
            [
                TxtChange {
                    added: true,
                    txt: text("new"),
                    interface_index: 14,
                },
                TxtChange {
                    added: false,
                    txt: text("old"),
                    interface_index: 14,
                },
            ]
        );
    }
}
