//! Real-time ETW session that reports every present made by one process.
//! Nothing is injected into the game; Windows itself emits these events.

use crate::stats::{Source, Tracker};
use std::mem::{size_of, zeroed};
use std::ptr::null;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::core::GUID;

const SESSION: &str = "FeatherFPS";

const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
const D3D9: GUID = GUID::from_u128(0x783aca0a_790e_4d7f_8451_aa850511c6b9);
const DXGKRNL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);

const DXGI_PRESENT: u16 = 42;
const DXGI_PRESENT_MPO: u16 = 55;
const D3D9_PRESENT: u16 = 1;
const KERNEL_PRESENT: u16 = 184;

const KEYWORD_EVENTS: u64 = 0x2;
const KEYWORD_KERNEL_PRESENT: u64 = 0x800_0000;

/// `DXGI_PRESENT_TEST`: asks whether a present would work, shows nothing.
const DXGI_PRESENT_TEST: u32 = 1;

/// Process whose presents are recorded; 0 records nothing.
static TARGET: AtomicU32 = AtomicU32::new(0);
static TRACKER: Mutex<Tracker> = Mutex::new(Tracker::new());

pub fn tracker() -> std::sync::MutexGuard<'static, Tracker> {
    TRACKER.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set_target(pid: u32) {
    if TARGET.load(Relaxed) != pid {
        let mut t = tracker();
        TARGET.store(pid, Relaxed);
        t.reset();
    }
}

/// EVENT_TRACE_PROPERTIES must be followed by room for the session name.
#[repr(C)]
struct Properties {
    p: EVENT_TRACE_PROPERTIES,
    name: [u16; 64],
}

impl Properties {
    fn new() -> Self {
        let mut s: Self = unsafe { zeroed() };
        s.p.Wnode.BufferSize = size_of::<Self>() as u32;
        s.p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        s.p.Wnode.ClientContext = 1; // QPC timestamps
        s.p.LoggerNameOffset = std::mem::offset_of!(Self, name) as u32;
        s
    }
}

pub struct Session {
    handle: CONTROLTRACE_HANDLE,
}

impl Session {
    /// Returns the Win32 error code on failure (5 = not enough rights).
    pub fn start() -> Result<Self, u32> {
        let name = crate::wide(SESSION);
        let mut handle: CONTROLTRACE_HANDLE = unsafe { zeroed() };
        let mut start = || {
            let mut props = Properties::new();
            props.p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
            props.p.BufferSize = 64; // KB
            props.p.MinimumBuffers = 4;
            props.p.MaximumBuffers = 32;
            props.p.FlushTimer = 1;
            unsafe { StartTraceW(&mut handle, name.as_ptr(), &mut props.p) }
        };
        let mut err = start();
        if err == ERROR_ALREADY_EXISTS {
            // Left over from a crash: sessions outlive their process.
            control(unsafe { zeroed() }, name.as_ptr(), EVENT_TRACE_CONTROL_STOP);
            err = start();
        }
        if err != 0 {
            return Err(err);
        }
        let session = Session { handle };
        session.enable(&DXGI, KEYWORD_EVENTS, &[DXGI_PRESENT, DXGI_PRESENT_MPO])?;
        session.enable(&D3D9, KEYWORD_EVENTS, &[D3D9_PRESENT])?;
        session.enable(&DXGKRNL, KEYWORD_KERNEL_PRESENT, &[KERNEL_PRESENT])?;

        let mut log: EVENT_TRACE_LOGFILEW = unsafe { zeroed() };
        log.LoggerName = name.as_ptr().cast_mut();
        log.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        let trace = unsafe { OpenTraceW(&mut log) };
        if trace.Value == u64::MAX {
            return Err(crate::last_error());
        }
        // ProcessTrace blocks until the session is stopped.
        std::thread::spawn(move || unsafe {
            ProcessTrace(&trace, 1, null(), null());
            CloseTrace(trace);
        });
        Ok(session)
    }

    /// Enable a provider, asking Windows to drop all but the given event ids
    /// before they reach us.
    fn enable(&self, provider: &GUID, keyword: u64, ids: &[u16]) -> Result<(), u32> {
        // EVENT_FILTER_EVENT_ID { FilterIn: u8, Reserved: u8, Count: u16, Events: [u16] }
        let mut filter = vec![1u16, ids.len() as u16];
        filter.extend_from_slice(ids);
        let mut desc = EVENT_FILTER_DESCRIPTOR {
            Ptr: filter.as_ptr() as u64,
            Size: (filter.len() * 2) as u32,
            Type: EVENT_FILTER_TYPE_EVENT_ID,
        };
        let mut params: ENABLE_TRACE_PARAMETERS = unsafe { zeroed() };
        params.Version = ENABLE_TRACE_PARAMETERS_VERSION_2;
        params.EnableFilterDesc = &mut desc;
        params.FilterDescCount = 1;
        let err = unsafe {
            EnableTraceEx2(
                self.handle,
                provider,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                TRACE_LEVEL_INFORMATION as u8,
                keyword,
                0,
                0,
                &params,
            )
        };
        if err == 0 { Ok(()) } else { Err(err) }
    }

    /// Deliver buffered events now instead of at ETW's one second timer.
    pub fn flush(&self) {
        control(self.handle, null(), EVENT_TRACE_CONTROL_FLUSH);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        control(self.handle, null(), EVENT_TRACE_CONTROL_STOP);
    }
}

fn control(handle: CONTROLTRACE_HANDLE, name: *const u16, code: EVENT_TRACE_CONTROL) {
    let mut props = Properties::new();
    unsafe { ControlTraceW(handle, name, &mut props.p, code) };
}

unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    let r = unsafe { &*record };
    let target = TARGET.load(Relaxed);
    if target == 0 || r.EventHeader.ProcessId != target || r.UserData.is_null() {
        return;
    }
    let data =
        unsafe { std::slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize) };
    let is_64_bit = r.EventHeader.Flags as u32 & EVENT_HEADER_FLAG_32_BIT_HEADER == 0;
    let id = r.EventHeader.EventDescriptor.Id;
    let Some((source, key)) = decode(&r.EventHeader.ProviderId, id, data, is_64_bit) else {
        return;
    };
    let mut t = tracker();
    // Re-check: the target may have changed while we waited for the lock.
    if TARGET.load(Relaxed) == target {
        t.present(source, key, r.EventHeader.TimeStamp);
    }
}

/// Which stream a present belongs to, or None if it is not a frame.
fn decode(provider: &GUID, id: u16, data: &[u8], is_64_bit: bool) -> Option<(Source, u64)> {
    let pointer = if is_64_bit { 8 } else { 4 };
    let uint = |at: usize, len: usize| {
        let mut b = [0u8; 8];
        b[..len].copy_from_slice(data.get(at..at + len)?);
        Some(u64::from_le_bytes(b))
    };
    match (provider.data1, id) {
        // { swap chain, flags, ... }
        (p, DXGI_PRESENT | DXGI_PRESENT_MPO) if p == DXGI.data1 => {
            let test = uint(pointer, 4)? as u32 & DXGI_PRESENT_TEST != 0;
            if test {
                None
            } else {
                Some((Source::Runtime, uint(0, pointer)?))
            }
        }
        (p, D3D9_PRESENT) if p == D3D9.data1 => Some((Source::Runtime, uint(0, pointer)?)),
        // { context: u32, window, ... }
        (p, KERNEL_PRESENT) if p == DXGKRNL.data1 => Some((Source::Kernel, uint(4, pointer)?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_dxgi_and_skips_test_presents() {
        let key = 0x1122_3344_5566_7788u64;
        let mut d = key.to_le_bytes().to_vec();
        d.extend([0; 8]);
        assert_eq!(decode(&DXGI, 42, &d, true), Some((Source::Runtime, key)));
        d[8] = 1;
        assert_eq!(decode(&DXGI, 42, &d, true), None);
        assert_eq!(decode(&DXGI, 42, &d[..4], true), None);
    }

    #[test]
    fn decodes_32_bit_payloads() {
        let d = [1, 0, 0, 0, 0xAA, 0, 0, 0];
        assert_eq!(
            decode(&DXGKRNL, 184, &d, false),
            Some((Source::Kernel, 0xAA))
        );
    }
}
