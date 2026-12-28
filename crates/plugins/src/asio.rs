//! ASIO drivers (64-bit Windows): the audio drivers interfaces and other programs install for low
//! latency, listed in the registry and loaded as COM objects.
//!
//! One driver runs at a time, with one playing and one recording client. All calls into it are made
//! on a thread of its own, which pumps messages as such drivers expect; its audio callback never
//! waits.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// What a device is listed as, so it is told from the system's own devices.
pub const PREFIX: &str = "ASIO: ";

/// What an open (or probed) driver is.
#[derive(Clone, Copy, Debug, Default)]
pub struct Info {
    pub rate: u32,
    pub inputs: u16,
    /// Frames per callback.
    pub block: u32,
    pub input_latency: u32,
    pub output_latency: u32,
}

/// Fills interleaved stereo.
pub type Output = Box<dyn FnMut(&mut [f32]) + Send>;
/// Takes interleaved frames of all the inputs, and how many there are in a frame.
pub type Input = Box<dyn FnMut(&[f32], usize) + Send>;

#[cfg(all(windows, target_pointer_width = "64"))]
pub use win::{drivers, play, probe, record};

/// Lets the client go when dropped; the driver is closed once it has none.
pub struct Guard {
    #[cfg_attr(not(all(windows, target_pointer_width = "64")), allow(dead_code))]
    id: u64,
}

#[cfg(all(windows, target_pointer_width = "64"))]
impl Drop for Guard {
    fn drop(&mut self) {
        win::detach(self.id);
    }
}

#[cfg(not(all(windows, target_pointer_width = "64")))]
mod other {
    use super::*;

    const NO: &str = "ASIO is only on 64-bit Windows";

    pub fn drivers() -> Vec<String> {
        Vec::new()
    }

    pub fn play(_: &str, _: u32, _: u32, _: Output, _: Arc<AtomicBool>) -> Result<(Info, Guard), String> {
        Err(NO.into())
    }

    pub fn record(_: &str, _: u32, _: Input) -> Result<(Info, Guard), String> {
        Err(NO.into())
    }

    pub fn probe(_: &str) -> Result<Info, String> {
        Err(NO.into())
    }
}
#[cfg(not(all(windows, target_pointer_width = "64")))]
pub use other::{drivers, play, probe, record};

#[cfg(all(windows, target_pointer_width = "64"))]
mod win {
    use super::*;
    use std::ffi::{CStr, c_void};
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::Duration;

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        x: i32,
        y: i32,
        private: u32,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, kind: u32) -> i32;
        fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, context: u32, iid: *const Guid, out: *mut *mut c_void) -> i32;
        fn CLSIDFromString(text: *const u16, out: *mut Guid) -> i32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(key: isize, sub: *const u16, options: u32, access: u32, out: *mut isize) -> i32;
        fn RegEnumKeyExW(key: isize, index: u32, name: *mut u16, len: *mut u32, r: *mut u32, class: *mut u16, class_len: *mut u32, time: *mut u64) -> i32;
        fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut c_void, len: *mut u32) -> i32;
        fn RegCloseKey(key: isize) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn PeekMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn GetDesktopWindow() -> *mut c_void;
    }

    const HKLM: isize = 0x8000_0002_u32 as i32 as isize;

    /// Says which step is next, when asked to (`LC_ASIO_TRACE`): a driver that hangs says nothing itself.
    fn trace(what: &str) {
        if std::env::var_os("LC_ASIO_TRACE").is_some() {
            eprintln!("asio: {what}");
        }
    }
    const KEY_READ: u32 = 0x2_0019;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// The installed drivers: name and class.
    fn installed() -> Vec<(String, String)> {
        let mut found = Vec::new();
        let mut key = 0isize;
        // SAFETY: NUL-terminated path, `key` receives the handle.
        if unsafe { RegOpenKeyExW(HKLM, wide("SOFTWARE\\ASIO").as_ptr(), 0, KEY_READ, &mut key) } != 0 {
            return found;
        }
        for index in 0..64 {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: the buffer and its length in characters.
            if unsafe { RegEnumKeyExW(key, index, name.as_mut_ptr(), &mut len, null_mut(), null_mut(), null_mut(), null_mut()) } != 0 {
                break;
            }
            let name = String::from_utf16_lossy(&name[..len as usize]);
            let mut class = [0u16; 64];
            let mut bytes = (class.len() * 2) as u32;
            // SAFETY: REG_SZ into a buffer of `bytes` bytes (RRF_RT_REG_SZ).
            let read = unsafe { RegGetValueW(key, wide(&name).as_ptr(), wide("CLSID").as_ptr(), 2, null_mut(), class.as_mut_ptr().cast(), &mut bytes) };
            if read == 0 {
                let end = class.iter().position(|c| *c == 0).unwrap_or(class.len());
                found.push((name, String::from_utf16_lossy(&class[..end])));
            }
        }
        // SAFETY: opened above.
        unsafe { RegCloseKey(key) };
        found
    }

    pub fn drivers() -> Vec<String> {
        installed().into_iter().map(|(name, _)| name).collect()
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct BufferInfo {
        is_input: i32,
        channel: i32,
        buffers: [*mut c_void; 2],
    }

    #[repr(C)]
    struct ChannelInfo {
        channel: i32,
        is_input: i32,
        is_active: i32,
        group: i32,
        kind: i32,
        name: [u8; 32],
    }

    #[repr(C)]
    struct Callbacks {
        buffer_switch: unsafe extern "system" fn(i32, i32),
        rate_changed: unsafe extern "system" fn(f64),
        message: unsafe extern "system" fn(i32, i32, *mut c_void, *mut f64) -> i32,
        time_info: unsafe extern "system" fn(*mut c_void, i32, i32) -> *mut c_void,
    }

    static CALLBACKS: Callbacks = Callbacks { buffer_switch, rate_changed, message, time_info };

    type This = *mut c_void;

    /// The driver interface, in the order of its methods.
    #[repr(C)]
    struct Vtbl {
        query: unsafe extern "system" fn(This, *const Guid, *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(This) -> u32,
        release: unsafe extern "system" fn(This) -> u32,
        init: unsafe extern "system" fn(This, *mut c_void) -> i32,
        driver_name: unsafe extern "system" fn(This, *mut u8),
        driver_version: unsafe extern "system" fn(This) -> i32,
        error_message: unsafe extern "system" fn(This, *mut u8),
        start: unsafe extern "system" fn(This) -> i32,
        stop: unsafe extern "system" fn(This) -> i32,
        channels: unsafe extern "system" fn(This, *mut i32, *mut i32) -> i32,
        latencies: unsafe extern "system" fn(This, *mut i32, *mut i32) -> i32,
        buffer_size: unsafe extern "system" fn(This, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
        can_rate: unsafe extern "system" fn(This, f64) -> i32,
        rate: unsafe extern "system" fn(This, *mut f64) -> i32,
        set_rate: unsafe extern "system" fn(This, f64) -> i32,
        clock_sources: unsafe extern "system" fn(This, *mut c_void, *mut i32) -> i32,
        set_clock_source: unsafe extern "system" fn(This, i32) -> i32,
        position: unsafe extern "system" fn(This, *mut c_void, *mut c_void) -> i32,
        channel_info: unsafe extern "system" fn(This, *mut ChannelInfo) -> i32,
        create_buffers: unsafe extern "system" fn(This, *mut BufferInfo, i32, i32, *const Callbacks) -> i32,
        dispose_buffers: unsafe extern "system" fn(This) -> i32,
        control_panel: unsafe extern "system" fn(This) -> i32,
        future: unsafe extern "system" fn(This, i32, *mut c_void) -> i32,
        output_ready: unsafe extern "system" fn(This) -> i32,
    }

    /// A loaded driver, released when dropped.
    struct Driver(This);

    impl Driver {
        fn load(name: &str) -> Result<Driver, String> {
            let class = installed().into_iter().find(|(n, _)| n == name).map(|(_, c)| c).ok_or_else(|| format!("'{name}' is not installed"))?;
            let mut guid = Guid(0, 0, 0, [0; 8]);
            // SAFETY: NUL-terminated text, `guid` receives the class.
            if unsafe { CLSIDFromString(wide(&class).as_ptr(), &mut guid) } < 0 {
                return Err(format!("'{name}' is registered wrongly"));
            }
            let mut object = null_mut();
            trace("create");
            // SAFETY: an in-process COM object; ASIO drivers answer to their class as interface.
            let made = unsafe { CoCreateInstance(&guid, null_mut(), 1, &guid, &mut object) };
            if made < 0 || object.is_null() {
                return Err(format!("'{name}' could not be loaded ({made:#x})"));
            }
            let driver = Driver(object);
            trace("init");
            // SAFETY: a live driver; the desktop window stands for the host's.
            if unsafe { (driver.v().init)(driver.0, GetDesktopWindow()) } == 0 {
                return Err(format!("'{name}' did not start: {}", driver.error()));
            }
            Ok(driver)
        }

        fn v(&self) -> &Vtbl {
            // SAFETY: the object begins with a pointer to its method table.
            unsafe { &**self.0.cast::<*const Vtbl>() }
        }

        fn error(&self) -> String {
            let mut text = [0u8; 256];
            // SAFETY: the driver writes at most 124 bytes.
            unsafe { (self.v().error_message)(self.0, text.as_mut_ptr()) };
            CStr::from_bytes_until_nul(&text).map(|t| t.to_string_lossy().into_owned()).unwrap_or_default()
        }

        fn channels(&self) -> Result<(usize, usize), String> {
            let (mut ins, mut outs) = (0, 0);
            // SAFETY: two outputs of a live driver.
            if unsafe { (self.v().channels)(self.0, &mut ins, &mut outs) } != 0 {
                return Err("the driver gives no channels".into());
            }
            Ok((ins.clamp(0, 32) as usize, outs.clamp(0, 2) as usize))
        }

        fn current_rate(&self) -> u32 {
            let mut rate = 0.0;
            // SAFETY: one output of a live driver.
            let ok = unsafe { (self.v().rate)(self.0, &mut rate) } == 0;
            if ok { rate as u32 } else { 0 }
        }
    }

    impl Drop for Driver {
        fn drop(&mut self) {
            // SAFETY: the reference `load` took.
            unsafe { (self.v().release)(self.0) };
        }
    }

    /// What the audio callback works with.
    struct Live {
        object: This,
        buffers: Vec<BufferInfo>,
        kinds: Vec<i32>,
        inputs: usize,
        frames: usize,
        heard: Vec<f32>,
        stereo: Vec<f32>,
    }

    static LIVE: AtomicPtr<Live> = AtomicPtr::new(null_mut());
    static OUTPUT: Mutex<Option<(u64, Output, Arc<AtomicBool>)>> = Mutex::new(None);
    static INPUT: Mutex<Option<(u64, Input)>> = Mutex::new(None);
    static IDS: AtomicU64 = AtomicU64::new(1);

    /// The bytes of one sample of a kind, if it is one that is handled.
    fn width(kind: i32) -> Option<usize> {
        match kind {
            16 => Some(2),
            17 => Some(3),
            18 | 19 | 24..=27 => Some(4),
            20 => Some(8),
            _ => None,
        }
    }

    /// Full scale of the 32-bit kinds that use only their low bits.
    fn scale(kind: i32) -> f64 {
        match kind {
            24 => 32768.0,
            25 => 131_072.0,
            26 => 524_288.0,
            27 => 8_388_608.0,
            _ => 2_147_483_648.0,
        }
    }

    /// # Safety
    /// `from` holds at least `i + 1` samples of `kind`.
    unsafe fn read(from: *const u8, i: usize, kind: i32) -> f32 {
        // SAFETY: within the buffer, by the caller.
        unsafe {
            match kind {
                16 => f32::from(from.cast::<i16>().add(i).read_unaligned()) / 32768.0,
                17 => {
                    let p = from.add(i * 3);
                    (i32::from_le_bytes([0, *p, *p.add(1), *p.add(2)]) as f64 / 2_147_483_648.0) as f32
                }
                19 => from.cast::<f32>().add(i).read_unaligned(),
                20 => from.cast::<f64>().add(i).read_unaligned() as f32,
                _ => (f64::from(from.cast::<i32>().add(i).read_unaligned()) / scale(kind)) as f32,
            }
        }
    }

    /// # Safety
    /// `to` holds at least `i + 1` samples of `kind`.
    unsafe fn write(to: *mut u8, i: usize, kind: i32, v: f32) {
        let v = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
        // SAFETY: within the buffer, by the caller.
        unsafe {
            match kind {
                16 => to.cast::<i16>().add(i).write_unaligned((v * 32767.0) as i16),
                17 => {
                    let bytes = ((f64::from(v) * 2_147_483_647.0) as i32).to_le_bytes();
                    let p = to.add(i * 3);
                    (*p, *p.add(1), *p.add(2)) = (bytes[1], bytes[2], bytes[3]);
                }
                19 => to.cast::<f32>().add(i).write_unaligned(v),
                20 => to.cast::<f64>().add(i).write_unaligned(f64::from(v)),
                _ => to.cast::<i32>().add(i).write_unaligned((f64::from(v) * (scale(kind) - 1.0)) as i32),
            }
        }
    }

    unsafe extern "system" fn buffer_switch(index: i32, _direct: i32) {
        // SAFETY: set before `start` and taken away after `stop`; the driver calls one at a time.
        let Some(live) = (unsafe { LIVE.load(Ordering::Acquire).as_mut() }) else { return };
        let half = usize::from(index != 0);
        let (frames, inputs) = (live.frames, live.inputs);
        if let Ok(mut client) = INPUT.try_lock()
            && let Some((_, take)) = client.as_mut()
            && inputs > 0
        {
            for (c, (info, kind)) in live.buffers.iter().zip(&live.kinds).take(inputs).enumerate() {
                let from = info.buffers[half].cast::<u8>();
                for i in 0..frames {
                    // SAFETY: each buffer holds `frames` samples of its kind.
                    live.heard[i * inputs + c] = unsafe { read(from, i, *kind) };
                }
            }
            take(&live.heard, inputs);
        }
        live.stereo.fill(0.0);
        if let Ok(mut client) = OUTPUT.try_lock()
            && let Some((_, fill, _)) = client.as_mut()
        {
            fill(&mut live.stereo);
        }
        let outputs = live.buffers.len() - inputs;
        for (c, (info, kind)) in live.buffers.iter().zip(&live.kinds).skip(inputs).enumerate() {
            let to = info.buffers[half].cast::<u8>();
            for i in 0..frames {
                let v = if outputs == 1 { (live.stereo[i * 2] + live.stereo[i * 2 + 1]) * 0.5 } else { live.stereo[i * 2 + c] };
                // SAFETY: each buffer holds `frames` samples of its kind.
                unsafe { write(to, i, *kind, v) };
            }
        }
        // SAFETY: the running driver; it may say it has no use for this.
        unsafe { ((**live.object.cast::<*const Vtbl>()).output_ready)(live.object) };
    }

    /// The driver wants to be opened again.
    fn reset() {
        if let Ok(client) = OUTPUT.try_lock()
            && let Some((_, _, failed)) = client.as_ref()
        {
            failed.store(true, Ordering::Relaxed);
        }
    }

    unsafe extern "system" fn rate_changed(_rate: f64) {}

    unsafe extern "system" fn message(selector: i32, value: i32, _: *mut c_void, _: *mut f64) -> i32 {
        match selector {
            // Which messages are understood.
            1 => i32::from(matches!(value, 2 | 3 | 5 | 6)),
            2 => 2,
            3 => {
                reset();
                1
            }
            5 | 6 => 1,
            _ => 0,
        }
    }

    unsafe extern "system" fn time_info(params: *mut c_void, index: i32, direct: i32) -> *mut c_void {
        // SAFETY: as the driver's own call.
        unsafe { buffer_switch(index, direct) };
        params
    }

    /// The running driver, owned by the ASIO thread.
    struct Open {
        name: String,
        /// What was asked for.
        wanted: (u32, u32),
        info: Info,
        // (Before the driver: the callback's buffers go first.)
        live: Box<Live>,
        driver: Driver,
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: stop, then no callback reads `live`, then the buffers go.
            unsafe {
                (self.driver.v().stop)(self.driver.0);
                LIVE.store(null_mut(), Ordering::Release);
                (self.driver.v().dispose_buffers)(self.driver.0);
            }
            self.live.buffers.clear();
        }
    }

    fn open(name: &str, rate: u32, buffer: u32) -> Result<Open, String> {
        let driver = Driver::load(name)?;
        trace("loaded");
        let v = driver.v();
        let (inputs, outputs) = driver.channels()?;
        if outputs == 0 {
            return Err(format!("'{name}' has no output"));
        }
        let mut now = driver.current_rate();
        trace(&format!("rate {now}"));
        let target = if rate != 0 { rate } else if now == 0 { 48000 } else { now };
        if target != now {
            // SAFETY: a live driver, asked before it is told.
            let changed = unsafe { (v.can_rate)(driver.0, f64::from(target)) == 0 && (v.set_rate)(driver.0, f64::from(target)) == 0 };
            now = driver.current_rate();
            if !changed && now == 0 {
                return Err(format!("'{name}' does not take {target} Hz: {}", driver.error()));
            }
        }
        let (mut min, mut max, mut preferred, mut step) = (0, 0, 0, 0);
        // SAFETY: four outputs of a live driver.
        if unsafe { (v.buffer_size)(driver.0, &mut min, &mut max, &mut preferred, &mut step) } != 0 {
            return Err(format!("'{name}' gives no buffer size: {}", driver.error()));
        }
        let mut frames = preferred;
        if buffer != 0 && max >= min && min > 0 {
            frames = (buffer.min(i32::MAX as u32) as i32).clamp(min, max);
            if step > 0 {
                frames = min + (frames - min) / step * step;
            } else if step == -1 {
                frames = (frames as u32).next_power_of_two() as i32;
                frames = frames.clamp(min, max);
            }
        }
        if !(1..=1 << 16).contains(&frames) {
            return Err(format!("'{name}' asks for a buffer of {frames} frames"));
        }
        trace("buffers");
        let channels = (0..inputs).map(|c| (1, c)).chain((0..outputs).map(|c| (0, c)));
        let mut buffers: Vec<BufferInfo> =
            channels.map(|(is_input, c)| BufferInfo { is_input, channel: c as i32, buffers: [null_mut(); 2] }).collect();
        // SAFETY: the array and its length; the callbacks are static.
        if unsafe { (v.create_buffers)(driver.0, buffers.as_mut_ptr(), buffers.len() as i32, frames, &CALLBACKS) } != 0 {
            return Err(format!("'{name}' could not be opened: {}", driver.error()));
        }
        let mut kinds = Vec::new();
        for b in &buffers {
            let mut info = ChannelInfo { channel: b.channel, is_input: b.is_input, is_active: 0, group: 0, kind: -1, name: [0; 32] };
            // SAFETY: one record of a live driver.
            let said = unsafe { (v.channel_info)(driver.0, &mut info) } == 0;
            if !said || width(info.kind).is_none() || b.buffers.contains(&null_mut()) {
                // SAFETY: made above.
                unsafe { (v.dispose_buffers)(driver.0) };
                return Err(format!("'{name}' uses a sample format LoopCraft does not know ({})", info.kind));
            }
            kinds.push(info.kind);
        }
        for (b, kind) in buffers.iter().zip(&kinds).skip(inputs) {
            for half in b.buffers {
                // SAFETY: each buffer holds `frames` samples of its kind: silence until the first call.
                unsafe { std::ptr::write_bytes(half.cast::<u8>(), 0, frames as usize * width(*kind).unwrap_or(0)) };
            }
        }
        let (mut input_latency, mut output_latency) = (0, 0);
        // SAFETY: two outputs of a driver with buffers.
        unsafe { (v.latencies)(driver.0, &mut input_latency, &mut output_latency) };
        let frames = frames as usize;
        let info = Info {
            rate: driver.current_rate().max(1),
            inputs: inputs as u16,
            block: frames as u32,
            input_latency: input_latency.max(0) as u32,
            output_latency: output_latency.max(0) as u32,
        };
        let live = Box::new(Live {
            object: driver.0,
            buffers,
            kinds,
            inputs,
            frames,
            heard: vec![0.0; frames * inputs.max(1)],
            stereo: vec![0.0; frames * 2],
        });
        let mut open = Open { name: name.into(), wanted: (rate, buffer), info, live, driver };
        LIVE.store(&mut *open.live, Ordering::Release);
        trace("start");
        // SAFETY: a driver with buffers, `LIVE` set for its callback.
        if unsafe { (open.driver.v().start)(open.driver.0) } != 0 {
            return Err(format!("'{name}' did not start: {}", open.driver.error()));
        }
        trace("running");
        Ok(open)
    }

    enum Client {
        Play { rate: u32, buffer: u32, fill: Output, failed: Arc<AtomicBool> },
        Record { rate: u32, take: Input },
    }

    enum Cmd {
        Attach(String, Client, Sender<Result<(Info, u64), String>>),
        Probe(String, Sender<Result<Info, String>>),
        Detach(u64, Sender<()>),
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn busy(open: &Open, name: &str) -> String {
        format!("ASIO uses one driver at a time: '{}' is in use, so '{name}' cannot open. Pick the same one for input and output", open.name)
    }

    fn attach(running: &mut Option<Open>, name: &str, client: Client) -> Result<(Info, u64), String> {
        if let Some(open) = running.as_ref().filter(|o| o.name != name) {
            return Err(busy(open, name));
        }
        // Another rate or buffer for the output: the driver is opened again.
        if let Client::Play { rate, buffer, .. } = &client
            && running.as_ref().is_some_and(|o| o.wanted != (*rate, *buffer) && (*rate, *buffer) != (0, 0))
        {
            *running = None;
        }
        if running.is_none() {
            let (rate, buffer) = match &client {
                Client::Play { rate, buffer, .. } => (*rate, *buffer),
                Client::Record { rate, .. } => (*rate, 0),
            };
            *running = Some(open(name, rate, buffer)?);
        }
        let info = running.as_ref().map(|o| o.info).ok_or("the driver closed")?;
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        match client {
            Client::Play { fill, failed, .. } => *lock(&OUTPUT) = Some((id, fill, failed)),
            Client::Record { take, .. } => *lock(&INPUT) = Some((id, take)),
        }
        Ok((info, id))
    }

    fn serve(commands: &Receiver<Cmd>) {
        // SAFETY: this thread's own apartment, for as long as the program runs.
        unsafe { CoInitializeEx(null_mut(), 2) };
        let mut running: Option<Open> = None;
        loop {
            match commands.recv_timeout(Duration::from_millis(10)) {
                Ok(Cmd::Attach(name, client, reply)) => {
                    let _ = reply.send(attach(&mut running, &name, client));
                }
                Ok(Cmd::Probe(name, reply)) => {
                    let said = match running.as_ref() {
                        Some(open) if open.name == name => Ok(open.info),
                        Some(open) => Err(busy(open, &name)),
                        None => Driver::load(&name).and_then(|d| {
                            Ok(Info { rate: d.current_rate(), inputs: d.channels()?.0 as u16, ..Info::default() })
                        }),
                    };
                    let _ = reply.send(said);
                }
                Ok(Cmd::Detach(id, reply)) => {
                    let mut output = lock(&OUTPUT);
                    if output.as_ref().is_some_and(|c| c.0 == id) {
                        *output = None;
                    }
                    let mut input = lock(&INPUT);
                    if input.as_ref().is_some_and(|c| c.0 == id) {
                        *input = None;
                    }
                    let unused = output.is_none() && input.is_none();
                    drop((output, input));
                    if unused {
                        running = None;
                    }
                    let _ = reply.send(());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let mut msg = Msg { hwnd: null_mut(), message: 0, wparam: 0, lparam: 0, time: 0, x: 0, y: 0, private: 0 };
            // SAFETY: this thread's own message queue.
            while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, 1) } != 0 {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    fn send(cmd: Cmd) -> Result<(), String> {
        static THREAD: OnceLock<Sender<Cmd>> = OnceLock::new();
        let thread = THREAD.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new().name("lc-asio".into()).spawn(move || serve(&rx));
            tx
        });
        thread.send(cmd).map_err(|_| "the ASIO thread stopped".to_string())
    }

    /// How long a driver has to answer.
    const PATIENCE: Duration = Duration::from_secs(8);

    fn client(name: &str, client: Client) -> Result<(Info, Guard), String> {
        let (tx, rx) = mpsc::channel();
        send(Cmd::Attach(name.into(), client, tx))?;
        let (info, id) = rx.recv_timeout(PATIENCE).map_err(|_| format!("'{name}' does not answer"))??;
        Ok((info, Guard { id }))
    }

    /// Plays through `name`; `failed` is set if the driver wants to be opened again.
    pub fn play(name: &str, rate: u32, buffer: u32, fill: Output, failed: Arc<AtomicBool>) -> Result<(Info, Guard), String> {
        client(name, Client::Play { rate, buffer, fill, failed })
    }

    /// Hears `name`, at `rate` Hz if the driver is not open yet and takes it (0: its own).
    pub fn record(name: &str, rate: u32, take: Input) -> Result<(Info, Guard), String> {
        client(name, Client::Record { rate, take })
    }

    /// The driver's rate and inputs, without starting it.
    pub fn probe(name: &str) -> Result<Info, String> {
        let (tx, rx) = mpsc::channel();
        send(Cmd::Probe(name.into(), tx))?;
        rx.recv_timeout(PATIENCE).map_err(|_| format!("'{name}' does not answer"))?
    }

    pub(super) fn detach(id: u64) {
        let (tx, rx) = mpsc::channel();
        if send(Cmd::Detach(id, tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    }
}

/// Opens every installed driver for a moment and says what it hears: needs the hardware, so it is
/// run by hand (`--ignored --nocapture`).
#[cfg(all(test, windows, target_pointer_width = "64"))]
mod hardware {
    use super::*;
    use std::sync::{Arc, Mutex, atomic::AtomicBool};

    #[test]
    #[ignore = "opens the installed audio drivers"]
    fn every_driver_opens_and_is_heard() {
        let only = std::env::var("LC_ASIO_ONLY").unwrap_or_default();
        // (Which buffers to ask for, as "64,128"; 0 is the driver's own.)
        let sizes = std::env::var("LC_ASIO_BUFFERS").unwrap_or_else(|_| "0".into());
        let sizes: Vec<u32> = sizes.split(',').filter_map(|size| size.parse().ok()).collect();
        let names: Vec<String> = drivers().into_iter().filter(|n| n.contains(&only)).collect();
        for (name, size) in names.into_iter().flat_map(|name| sizes.iter().map(move |size| (name.clone(), *size))) {
            let heard = Arc::new(Mutex::new((0usize, 0usize, Vec::<f32>::new())));
            let h = heard.clone();
            let take: Input = Box::new(move |data: &[f32], channels: usize| {
                let Ok(mut h) = h.lock() else { return };
                h.0 += 1;
                h.1 += data.len() / channels;
                h.2.resize(channels, 0.0);
                for frame in data.chunks(channels) {
                    for (peak, s) in h.2.iter_mut().zip(frame) {
                        *peak = peak.max(s.abs());
                    }
                }
            });
            let silence: Output = Box::new(|_| {});
            match play(&name, 0, size, silence, Arc::new(AtomicBool::new(false))) {
                Err(e) => println!("{name}: {e}"),
                Ok((info, _out)) => match record(&name, 0, take) {
                    Err(e) => println!("{name}: opens ({info:?}), input: {e}"),
                    Ok((_, _in)) => {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        let h = heard.lock().map(|h| h.clone()).unwrap_or_default();
                        println!("{name} asked {size}: {info:?} callbacks {} frames {} peaks {:?}", h.0, h.1, h.2);
                    }
                },
            }
        }
    }
}