//! The host for VST2 plugins (`.dll` files), on Windows. The C interface below is written out by
//! hand from its publicly known layout; no Steinberg SDK code is in it.

use std::cell::Cell;
use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Instant;

use loopcraft_audio::hosted::{Change, Note, Param, Plugin as Played, Saver, Touch, Transport};

use crate::key::Key;
use crate::{guard, main_thread};

const MAGIC: i32 = 0x5673_7450; // "VstP"

#[repr(C)]
struct AEffect {
    magic: i32,
    dispatcher: Option<unsafe extern "C" fn(*mut AEffect, i32, i32, isize, *mut c_void, f32) -> isize>,
    process: *const c_void,
    set_parameter: Option<unsafe extern "C" fn(*mut AEffect, i32, f32)>,
    get_parameter: Option<unsafe extern "C" fn(*mut AEffect, i32) -> f32>,
    num_programs: i32,
    num_params: i32,
    num_inputs: i32,
    num_outputs: i32,
    flags: i32,
    resvd1: isize,
    resvd2: isize,
    initial_delay: i32,
    real_qualities: i32,
    off_qualities: i32,
    io_ratio: f32,
    object: *mut c_void,
    user: *mut c_void,
    unique_id: i32,
    version: i32,
    process_replacing: Option<unsafe extern "C" fn(*mut AEffect, *const *mut f32, *const *mut f32, i32)>,
}

const HAS_EDITOR: i32 = 1;
const PROGRAM_CHUNKS: i32 = 1 << 5;
const IS_SYNTH: i32 = 1 << 8;

const OPEN: i32 = 0;
const CLOSE: i32 = 1;
const GET_PARAM_NAME: i32 = 8;
const SET_SAMPLE_RATE: i32 = 10;
const SET_BLOCK_SIZE: i32 = 11;
const MAINS_CHANGED: i32 = 12;
const EDIT_GET_RECT: i32 = 13;
const EDIT_OPEN: i32 = 14;
const EDIT_CLOSE: i32 = 15;
const EDIT_IDLE: i32 = 19;
const GET_CHUNK: i32 = 23;
const SET_CHUNK: i32 = 24;
const PROCESS_EVENTS: i32 = 25;
const GET_CATEGORY: i32 = 35;
const GET_EFFECT_NAME: i32 = 45;
const GET_VENDOR: i32 = 47;
const GET_PRODUCT: i32 = 48;
const SHELL_NEXT: i32 = 70;
const START_PROCESS: i32 = 71;
const STOP_PROCESS: i32 = 72;

const CATEGORY_SYNTH: isize = 2;
const CATEGORY_SHELL: isize = 10;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TimeInfo {
    sample_pos: f64,
    sample_rate: f64,
    nano_seconds: f64,
    ppq_pos: f64,
    tempo: f64,
    bar_start_pos: f64,
    cycle_start_pos: f64,
    cycle_end_pos: f64,
    numerator: i32,
    denominator: i32,
    smpte_offset: i32,
    smpte_frame_rate: i32,
    samples_to_next_clock: i32,
    flags: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MidiEvent {
    kind: i32,
    byte_size: i32,
    delta_frames: i32,
    flags: i32,
    note_length: i32,
    note_offset: i32,
    data: [u8; 4],
    detune: i8,
    note_off_velocity: u8,
    reserved1: u8,
    reserved2: u8,
}

const MOST_EVENTS: usize = 512;

#[repr(C)]
struct Events {
    count: i32,
    reserved: isize,
    events: [*mut MidiEvent; MOST_EVENTS],
}

#[repr(C)]
struct Rect {
    top: i16,
    left: i16,
    bottom: i16,
    right: i16,
}

type Callback = unsafe extern "C" fn(*mut AEffect, i32, i32, isize, *mut c_void, f32) -> isize;
type Entry = unsafe extern "C" fn(Callback) -> *mut AEffect;

/// What the host keeps for one copy; the plugin's `resvd1`, the field reserved for the host,
/// points at it.
struct HostData {
    time: std::cell::UnsafeCell<TimeInfo>,
    rate: f32,
    block: usize,
    /// The sub-plugin a shell is asked to make.
    shell_id: i32,
    /// The size its editor asked for.
    resize: Mutex<Option<(u32, u32)>>,
    /// It is played into a file, not to be heard.
    for_file: AtomicBool,
}

thread_local! {
    /// The sub-plugin id while a shell's entry runs, before there is a copy to hang it on.
    static MAKING: Cell<i32> = const { Cell::new(0) };
    static AUDIO: Cell<bool> = const { Cell::new(false) };
}

/// # Safety
/// `ptr` has room for `text` and a NUL: VST2 gives 64 bytes or more for these.
unsafe fn put(ptr: *mut c_void, text: &str) {
    if !ptr.is_null() {
        // SAFETY: as the function says.
        unsafe {
            std::ptr::copy_nonoverlapping(text.as_ptr(), ptr.cast::<u8>(), text.len());
            ptr.cast::<u8>().add(text.len()).write(0);
        }
    }
}

unsafe extern "C" fn host(effect: *mut AEffect, opcode: i32, index: i32, value: isize, ptr: *mut c_void, _opt: f32) -> isize {
    // SAFETY: the plugin calls back with null or a copy of its own; `resvd1` is ours.
    let data = unsafe { effect.as_ref().and_then(|e| (e.resvd1 as *const HostData).as_ref()) };
    match opcode {
        1 => 2400, // version
        2 => data.map_or_else(|| MAKING.with(Cell::get), |d| d.shell_id) as isize,
        // A knob of its editor moved, or its program changed (what it says of the changes the
        // render hands it is no edit).
        0 | 42 => {
            if !AUDIO.with(Cell::get) {
                crate::edited();
            }
            1
        }
        6 => 1, // wants MIDI
        // What it delays its sound by changed: read on the main thread.
        13 => {
            crate::wake();
            1
        }
        7 => data.map_or(0, |d| d.time.get() as isize),
        15 => {
            let Some(d) = data else { return 0 };
            let (w, h) = (u32::try_from(index).unwrap_or(0), u32::try_from(value).unwrap_or(0));
            if w == 0 || h == 0 {
                return 0;
            }
            *d.resize.lock().unwrap_or_else(PoisonError::into_inner) = Some((w, h));
            crate::wake();
            1
        }
        16 => data.map_or(44_100, |d| d.rate as isize),
        17 => data.map_or(512, |d| d.block as isize),
        23 => {
            if AUDIO.with(Cell::get) {
                if data.is_some_and(|d| d.for_file.load(Ordering::Acquire)) { 4 } else { 2 }
            } else {
                1
            }
        }
        32 => {
            // SAFETY: VST2 hands a buffer of 64 bytes.
            unsafe { put(ptr, "Storyteller") };
            1
        }
        33 => {
            // SAFETY: as above.
            unsafe { put(ptr, "LoopCraft") };
            1
        }
        34 => 1000,
        37 => {
            if ptr.is_null() {
                return 0;
            }
            // SAFETY: a NUL-terminated name of what the plugin asks about.
            let can = unsafe { std::ffi::CStr::from_ptr(ptr.cast::<c_char>()) }.to_bytes();
            let yes: &[&[u8]] = &[b"sendVstEvents", b"sendVstMidiEvent", b"sendVstTimeInfo", b"sizeWindow", b"shellCategory", b"supplyIdle"];
            isize::from(yes.contains(&can))
        }
        38 => 1, // English
        44 => {
            // A knob of its editor was let go.
            crate::edited();
            1
        }
        _ => 0,
    }
}

fn dispatch(effect: *mut AEffect, opcode: i32, index: i32, value: isize, ptr: *mut c_void, opt: f32) -> isize {
    // SAFETY: a live copy of a plugin, called as VST2 says.
    unsafe { (*effect).dispatcher.map_or(0, |d| d(effect, opcode, index, value, ptr, opt)) }
}

fn text(effect: *mut AEffect, opcode: i32, index: i32) -> String {
    // Far more room than VST2 allows: plenty of plugins write past its limits.
    let mut buffer = [0u8; 1024];
    dispatch(effect, opcode, index, 0, buffer.as_mut_ptr().cast(), 0.0);
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(buffer.get(..end).unwrap_or(&[])).trim().to_string()
}

/// A plugin file, loaded. It stays loaded for the life of the program: many VST2 plugins crash
/// when their library is let go.
pub struct Library {
    path: PathBuf,
    entry: Entry,
}

static LIBRARIES: Mutex<Vec<Arc<Library>>> = Mutex::new(Vec::new());

impl Library {
    /// `Ok(None)` for a `.dll` that is no VST2 plugin.
    pub fn open(path: &Path) -> Result<Option<Arc<Library>>, String> {
        let mut all = LIBRARIES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lib) = all.iter().find(|lib| lib.path == path) {
            return Ok(Some(lib.clone()));
        }
        let name = path.display();
        #[cfg(windows)]
        // SAFETY: loading runs the library's own start-up code. The folder it is in is searched
        // for the libraries it needs.
        let library: libloading::Library = unsafe {
            libloading::os::windows::Library::load_with_flags(path, libloading::os::windows::LOAD_WITH_ALTERED_SEARCH_PATH)
        }
        .map_err(|e| format!("{name} could not be loaded: {e}"))?
        .into();
        #[cfg(not(windows))]
        // SAFETY: as above.
        let library = unsafe { libloading::Library::new(path) }.map_err(|e| format!("{name} could not be loaded: {e}"))?;
        // SAFETY: the two names VST2 gives the entry, with its signature.
        let entry = unsafe { library.get::<Entry>(b"VSTPluginMain\0").or_else(|_| library.get::<Entry>(b"main\0")).map(|s| *s) };
        std::mem::forget(library);
        let Ok(entry) = entry else { return Ok(None) };
        let lib = Arc::new(Library { path: path.to_path_buf(), entry });
        all.push(lib.clone());
        Ok(Some(lib))
    }

    /// Makes a copy (not opened yet) of the sub-plugin `id` for a shell, of the only one else.
    fn make(&self, data: &HostData) -> Result<*mut AEffect, String> {
        let name = self.path.display();
        MAKING.with(|m| m.set(data.shell_id));
        let entry = self.entry;
        // SAFETY: the file's entry, handed our callback.
        let effect = guard::call(|| unsafe { entry(host) }).map_err(|code| format!("{name} crashed as it started: {}", guard::describe(code)))?;
        // SAFETY: what the entry returned: null or a copy.
        if unsafe { effect.as_ref() }.is_none_or(|e| e.magic != MAGIC) {
            return Err(format!("{name} made no plugin"));
        }
        // SAFETY: a copy just made; `data` outlives it.
        unsafe { (*effect).resvd1 = std::ptr::from_ref(data) as isize };
        Ok(effect)
    }
}

fn host_data(rate: f32, block: usize, shell_id: i32) -> Box<HostData> {
    Box::new(HostData { time: std::cell::UnsafeCell::new(TimeInfo::default()), rate, block, shell_id, resize: Mutex::new(None), for_file: AtomicBool::new(false) })
}

/// A plugin a file offers.
pub struct Description {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub instrument: bool,
}

/// What `path` offers: none for a `.dll` that is no plugin. What the scanning process runs.
pub fn look_inside(path: &Path) -> Result<Vec<Description>, String> {
    let Some(lib) = Library::open(path)? else { return Ok(Vec::new()) };
    let data = host_data(44_100.0, 512, 0);
    let effect = lib.make(&data)?;
    let stem = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let found = guard::call(|| {
        dispatch(effect, OPEN, 0, 0, std::ptr::null_mut(), 0.0);
        let category = dispatch(effect, GET_CATEGORY, 0, 0, std::ptr::null_mut(), 0.0);
        let vendor = text(effect, GET_VENDOR, 0);
        let mut out = Vec::new();
        if category == CATEGORY_SHELL {
            loop {
                let mut buffer = [0u8; 1024];
                let id = dispatch(effect, SHELL_NEXT, 0, 0, buffer.as_mut_ptr().cast(), 0.0) as i32;
                if id == 0 || out.len() >= 4096 {
                    break;
                }
                let end = buffer.iter().position(|c| *c == 0).unwrap_or(0);
                let name = String::from_utf8_lossy(buffer.get(..end).unwrap_or(&[])).into_owned();
                out.push(Description { id: format!("{:08X}", id as u32), name, vendor: vendor.clone(), instrument: false });
            }
        } else {
            // SAFETY: the live copy made above.
            let (flags, uid) = unsafe { ((*effect).flags, (*effect).unique_id) };
            let name = [text(effect, GET_EFFECT_NAME, 0), text(effect, GET_PRODUCT, 0)].into_iter().find(|n| !n.is_empty()).unwrap_or(stem);
            let instrument = flags & IS_SYNTH != 0 || category == CATEGORY_SYNTH;
            out.push(Description { id: format!("{:08X}", uid as u32), name, vendor, instrument });
        }
        dispatch(effect, CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
        out
    });
    found.map_err(|code| format!("{} crashed as it was looked at: {}", path.display(), guard::describe(code)))
}

/// Where VST2 plugins are installed on Windows.
pub fn folders() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if cfg!(windows) {
        let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
        if let Some(programs) = env("PROGRAMFILES") {
            v.push(programs.join("VstPlugins"));
            v.push(programs.join("Steinberg").join("VstPlugins"));
        }
        if let Some(common) = env("COMMONPROGRAMFILES") {
            v.push(common.join("VST2"));
            v.push(common.join("Steinberg").join("VST2"));
        }
    }
    v
}

/// The `.dll` files in `folders` and the folders under them.
pub fn files(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !cfg!(windows) {
        return out;
    }
    let mut open: Vec<(PathBuf, usize)> = folders.iter().map(|dir| (dir.clone(), 0)).collect();
    while let Some((dir, depth)) = open.pop() {
        for item in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = item.path();
            let is = |ext: &str| path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext));
            if path.is_dir() {
                // A VST3 bundle holds a `.dll`-like binary of its own.
                if depth < 8 && !is("vst3") {
                    open.push((path, depth + 1));
                }
            } else if is("dll") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// One copy of a plugin, set up to play at one rate.
pub struct Instance {
    effect: *mut AEffect,
    data: Box<HostData>,
    pub name: String,
    crashed: AtomicU32,
    editor: Mutex<Option<crate::editor::Window>>,
    params: Vec<Param>,
    /// The frames it delays its sound by, as it last said.
    late: Arc<AtomicU32>,
}

// SAFETY: VST2 has a copy called from the interface's thread and the audio thread, which is what
// is done here; loading, saving and the editor go through `main_thread`.
unsafe impl Send for Instance {}
// SAFETY: as above.
unsafe impl Sync for Instance {}

static INSTANCES: Mutex<Vec<(u64, Weak<Instance>)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1 << 61);

pub(crate) fn instance(handle: u64) -> Option<Arc<Instance>> {
    INSTANCES.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(h, _)| *h == handle).and_then(|(_, i)| i.upgrade())
}

pub(crate) fn instances() -> Vec<Arc<Instance>> {
    let mut all = INSTANCES.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|(_, i)| i.strong_count() > 0);
    all.iter().filter_map(|(_, i)| i.upgrade()).collect()
}

impl Instance {
    fn new(path: &Path, id: &str, state: &[u8], rate: f32, max_block: usize) -> Result<Instance, String> {
        let lib = Library::open(path)?.ok_or_else(|| format!("{} is no VST2 plugin", path.display()))?;
        let uid = u32::from_str_radix(id, 16).map_err(|_| format!("{id} is no VST2 id"))? as i32;
        let data = host_data(rate, max_block, uid);
        let effect = lib.make(&data)?;
        let name = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let mut made =
            Instance { effect, data, name, crashed: AtomicU32::new(0), editor: Mutex::new(None), params: Vec::new(), late: Arc::default() };
        let block = isize::try_from(max_block).unwrap_or(4096);
        made.call(|e| {
            dispatch(e, OPEN, 0, 0, std::ptr::null_mut(), 0.0);
            dispatch(e, SET_SAMPLE_RATE, 0, 0, std::ptr::null_mut(), rate);
            dispatch(e, SET_BLOCK_SIZE, 0, block, std::ptr::null_mut(), 0.0);
        })?;
        let title = made.call(|e| text(e, GET_EFFECT_NAME, 0))?;
        if !title.is_empty() {
            made.name = title;
        }
        made.params = made.call(|e| {
            // SAFETY: the live copy.
            let (count, get) = unsafe { ((*e).num_params.clamp(0, 1 << 14), (*e).get_parameter) };
            (0..count)
                .map(|i| {
                    // SAFETY: a parameter the copy says it has.
                    let value = get.map_or(0.0, |get| unsafe { get(e, i) });
                    let value = if value.is_finite() { f64::from(value.clamp(0.0, 1.0)) } else { 0.0 };
                    Param {
                        id: i as u32,
                        name: text(e, GET_PARAM_NAME, i),
                        min: 0.0,
                        max: 1.0,
                        default: value,
                        normal_default: value,
                        steps: 0,
                        automatable: true,
                    }
                })
                .collect()
        })?;
        if !state.is_empty() && !made.load(state) {
            log::warn!("{} did not take its saved state: it starts from its defaults", made.name);
        }
        made.call(|e| {
            dispatch(e, MAINS_CHANGED, 0, 1, std::ptr::null_mut(), 0.0);
        })?;
        made.late.store(made.delay(), Ordering::Release);
        Ok(made)
    }

    /// The frames it says it delays its sound by.
    fn delay(&self) -> u32 {
        // SAFETY: the live copy; a plain field.
        u32::try_from(unsafe { (*self.effect).initial_delay }).unwrap_or(0)
    }

    fn call<R>(&self, f: impl FnOnce(*mut AEffect) -> R) -> Result<R, String> {
        if let Some(code) = self.crash() {
            return Err(format!("{} was stopped after {}", self.name, guard::describe(code)));
        }
        let effect = self.effect;
        guard::call(|| f(effect)).map_err(|code| {
            self.crashed.store(code, Ordering::Release);
            guard::stopped(&self.name, code)
        })
    }

    pub fn crash(&self) -> Option<u32> {
        Some(self.crashed.load(Ordering::Acquire)).filter(|code| *code != 0)
    }

    fn flags(&self) -> i32 {
        // SAFETY: the live copy; a plain field.
        unsafe { (*self.effect).flags }
    }

    /// Its state: `C` and its own chunk, or `P` and every parameter's value.
    fn save(&self) -> Option<Vec<u8>> {
        if self.flags() & PROGRAM_CHUNKS != 0 {
            self.call(|e| {
                let mut chunk: *const u8 = std::ptr::null();
                let size = dispatch(e, GET_CHUNK, 0, 0, (&raw mut chunk).cast(), 0.0);
                let size = usize::try_from(size).unwrap_or(0);
                if chunk.is_null() || size == 0 || size > loopcraft_project::hosted::MAX_STATE / 2 {
                    return None;
                }
                let mut out = vec![b'C'];
                // SAFETY: the plugin says its chunk is `size` bytes at `chunk`.
                out.extend_from_slice(unsafe { std::slice::from_raw_parts(chunk, size) });
                Some(out)
            })
            .ok()
            .flatten()
        } else {
            self.call(|e| {
                // SAFETY: the live copy.
                let (count, get) = unsafe { ((*e).num_params.clamp(0, 1 << 14), (*e).get_parameter) };
                let mut out = vec![b'P'];
                for i in 0..count {
                    // SAFETY: a parameter the copy says it has.
                    out.extend_from_slice(&get.map_or(0.0, |get| unsafe { get(e, i) }).to_le_bytes());
                }
                out
            })
            .ok()
        }
    }

    fn load(&self, state: &[u8]) -> bool {
        match state.split_first() {
            Some((b'C', chunk)) if self.flags() & PROGRAM_CHUNKS != 0 => {
                let mut copy = chunk.to_vec();
                let size = isize::try_from(copy.len()).unwrap_or(0);
                self.call(|e| {
                    dispatch(e, SET_CHUNK, 0, size, copy.as_mut_ptr().cast(), 0.0);
                })
                .is_ok()
            }
            Some((b'P', values)) => self
                .call(|e| {
                    // SAFETY: the live copy.
                    let (count, set) = unsafe { ((*e).num_params, (*e).set_parameter) };
                    for (i, bytes) in (0..count).zip(values.chunks_exact(4)) {
                        let mut raw = [0; 4];
                        raw.copy_from_slice(bytes);
                        // SAFETY: a parameter the copy says it has.
                        set.inspect(|set| unsafe { set(e, i, f32::from_le_bytes(raw)) });
                    }
                })
                .is_ok(),
            _ => false,
        }
    }

    pub fn has_editor(&self) -> bool {
        self.flags() & HAS_EDITOR != 0 && self.crash().is_none()
    }

    fn editor_size(&self) -> (u32, u32) {
        self.call(|e| {
            let mut rect: *const Rect = std::ptr::null();
            dispatch(e, EDIT_GET_RECT, 0, 0, (&raw mut rect).cast(), 0.0);
            // SAFETY: null, or the rectangle the plugin keeps for its editor.
            unsafe { rect.as_ref() }.map(|r| {
                let side = |a: i16, b: i16| u32::try_from(i32::from(b) - i32::from(a)).unwrap_or(0);
                (side(r.left, r.right), side(r.top, r.bottom))
            })
        })
        .ok()
        .flatten()
        .filter(|(w, h)| *w > 0 && *h > 0)
        .unwrap_or((640, 480))
    }

    /// Shows its editor in a window of the host's. Main thread.
    pub fn open_editor(&self, title: &str) -> Result<(), String> {
        if let Some(window) = self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_ref().filter(|w| !w.closed()) {
            window.raise();
            return Ok(());
        }
        self.close_editor();
        let (width, height) = self.editor_size();
        let mut window = crate::editor::Window::open(title, width.clamp(16, 8192), height.clamp(16, 8192), false)?;
        let parent = window.handle();
        self.call(|e| {
            dispatch(e, EDIT_OPEN, 0, 0, parent, 0.0);
        })?;
        // Many know their size only once open.
        let (width, height) = self.editor_size();
        window.resize(width.clamp(16, 8192), height.clamp(16, 8192));
        window.show();
        *self.editor.lock().unwrap_or_else(PoisonError::into_inner) = Some(window);
        Ok(())
    }

    pub fn editor_open(&self) -> bool {
        self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|window| !window.closed())
    }

    pub fn close_editor(&self) {
        let window = self.editor.lock().unwrap_or_else(PoisonError::into_inner).take();
        if window.is_some() {
            let _ = self.call(|e| {
                dispatch(e, EDIT_CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
            });
        }
    }

    /// When its editor wants to be idled again; `None` while it shows none. Main thread.
    pub(crate) fn idle(&self) -> Option<std::time::Instant> {
        let delay = self.delay();
        if self.late.swap(delay, Ordering::AcqRel) != delay {
            crate::late();
        }
        let resize = self.data.resize.lock().unwrap_or_else(PoisonError::into_inner).take();
        let closed = {
            let mut editor = self.editor.lock().unwrap_or_else(PoisonError::into_inner);
            let window = editor.as_mut()?;
            if let Some((width, height)) = resize {
                window.resize(width, height);
            }
            window.closed() || self.crash().is_some()
        };
        if closed {
            self.close_editor();
            return None;
        }
        let _ = self.call(|e| {
            dispatch(e, EDIT_IDLE, 0, 0, std::ptr::null_mut(), 0.0);
        });
        Some(std::time::Instant::now() + std::time::Duration::from_millis(30))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.close_editor();
        let closed = self.call(|e| {
            dispatch(e, MAINS_CHANGED, 0, 0, std::ptr::null_mut(), 0.0);
            dispatch(e, CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
        });
        if closed.is_err() {
            // A crashed copy may still call the host: what it points at is left for it.
            let left = std::mem::replace(&mut self.data, host_data(0.0, 0, 0));
            std::mem::forget(left);
        }
    }
}

/// A copy of a VST2 plugin as the render plays it.
struct Vst2 {
    instance: Option<Arc<Instance>>,
    /// When it was made: it is given time to settle before it is taken down.
    made: Instant,
    handle: u64,
    instrument: bool,
    processing: bool,
    /// Every note is to end before the next block.
    hush: bool,
    midi: Vec<MidiEvent>,
    events: Box<Events>,
    pending: Vec<Change>,
    /// The two sides it works on; an effect's inputs past them are its sidechain.
    input: Vec<Vec<f32>>,
    key: Key,
    output: Vec<Vec<f32>>,
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    block: usize,
}

// SAFETY: the pointers it holds point into its own buffers, used only by the one thread that
// holds it.
unsafe impl Send for Vst2 {}

/// Makes a copy of plugin `id` of the file at `path` for the render. Any thread.
pub fn load(path: &Path, id: &str, state: &[u8], rate: f32, max_block: usize) -> Result<Box<dyn Played>, String> {
    let (path, id, state) = (path.to_path_buf(), id.to_string(), state.to_vec());
    main_thread::run(move || {
        let instance = Instance::new(&path, &id, &state, rate, max_block)?;
        // SAFETY: the live copy; plain fields.
        let (ins, outs) = unsafe { ((*instance.effect).num_inputs, (*instance.effect).num_outputs) };
        let instrument = instance.flags() & IS_SYNTH != 0;
        let room = |n: i32| (0..n.clamp(0, 64)).map(|_| vec![0.0; max_block]).collect::<Vec<Vec<f32>>>();
        let handle = NEXT.fetch_add(1, Ordering::Relaxed);
        let instance = Arc::new(instance);
        INSTANCES.lock().unwrap_or_else(PoisonError::into_inner).push((handle, Arc::downgrade(&instance)));
        let (input, output) = (room(ins.min(2)), room(outs));
        let key = Key::new(ins.clamp(2, 64) as usize - 2, max_block);
        Ok(Box::new(Vst2 {
            instance: Some(instance),
            made: Instant::now(),
            handle,
            instrument,
            processing: false,
            hush: false,
            midi: Vec::with_capacity(MOST_EVENTS),
            events: Box::new(Events { count: 0, reserved: 0, events: [std::ptr::null_mut(); MOST_EVENTS] }),
            pending: Vec::with_capacity(512),
            in_ptrs: Vec::with_capacity(input.len() + key.channels()),
            out_ptrs: Vec::with_capacity(output.len()),
            input,
            key,
            output,
            block: max_block,
        }) as Box<dyn Played>)
    })?
}

/// A note or touch as a MIDI 1.0 message on the first channel.
fn midi(n: &Note) -> [u8; 4] {
    let level = |v: f32| (v.clamp(0.0, 1.0) * 127.0).round() as u8;
    let key = n.key.min(127);
    match n.touch {
        Touch::Key if n.vel > 0.0 => [0x90, key, level(n.vel).max(1), 0],
        Touch::Key => [0x80, key, 0, 0],
        Touch::Pressure => [0xA0, key, level(n.vel), 0],
        Touch::ChannelPressure => [0xD0, level(n.vel), 0, 0],
        Touch::Bend => {
            let wheel = ((n.vel.clamp(-1.0, 1.0) + 1.0) * 8192.0).round().min(16383.0) as u16;
            [0xE0, (wheel & 0x7F) as u8, (wheel >> 7) as u8, 0]
        }
    }
}

fn time_of(t: &Transport, rate: f32) -> TimeInfo {
    let cycle = t.cycle;
    // Playing, ppq, tempo, bar, time signature; and the loop when there is one.
    let mut flags = 512 | 1024 | 2048 | 8192;
    if t.playing {
        flags |= 2;
    }
    if cycle.is_some() {
        flags |= 4 | 4096;
    }
    TimeInfo {
        sample_pos: t.samples as f64,
        sample_rate: f64::from(rate),
        ppq_pos: t.quarters,
        tempo: if t.tempo.is_finite() && t.tempo > 0.0 { t.tempo } else { 120.0 },
        bar_start_pos: t.bar_start,
        cycle_start_pos: cycle.map_or(0.0, |c| c.start),
        cycle_end_pos: cycle.map_or(0.0, |c| c.end),
        numerator: i32::try_from(t.beats.max(1)).unwrap_or(4),
        denominator: i32::try_from(t.unit.max(1)).unwrap_or(4),
        flags,
        ..TimeInfo::default()
    }
}

impl Played for Vst2 {
    fn process(&mut self, notes: &[Note], transport: &Transport, l: &mut [f32], r: &mut [f32]) {
        let Some(instance) = self.instance.as_ref().filter(|i| i.crash().is_none()) else {
            if self.instrument {
                l.fill(0.0);
                r.fill(0.0);
            }
            self.pending.clear();
            return;
        };
        let frames = l.len().min(r.len()).min(self.block);
        if frames == 0 {
            self.pending.clear();
            return;
        }
        AUDIO.with(|a| a.set(true));
        // SAFETY: only this thread writes it, between blocks; the plugin reads it during one.
        unsafe { *instance.data.time.get() = time_of(transport, instance.data.rate) };
        if !self.processing {
            self.processing = instance.call(|e| dispatch(e, START_PROCESS, 0, 0, std::ptr::null_mut(), 0.0)).is_ok();
        }
        self.midi.clear();
        let event = |at: u32, data: [u8; 4]| MidiEvent {
            kind: 1,
            byte_size: size_of::<MidiEvent>() as i32,
            delta_frames: at as i32,
            data,
            ..MidiEvent::default()
        };
        if std::mem::take(&mut self.hush) {
            self.midi.push(event(0, [0xB0, 123, 0, 0]));
        }
        for n in notes.iter().filter(|n| (n.at as usize) < frames) {
            if self.midi.len() < MOST_EVENTS {
                self.midi.push(event(n.at, midi(n)));
            }
        }
        for (slot, m) in self.events.events.iter_mut().zip(self.midi.iter_mut()) {
            *slot = std::ptr::from_mut(m);
        }
        self.events.count = self.midi.len() as i32;

        // The sound in: the render's two sides, a mono input their mix.
        let ins = self.input.len();
        for (i, side) in self.input.iter_mut().enumerate() {
            let Some(side) = side.get_mut(..frames) else { continue };
            match (ins, i) {
                (1, _) => side.iter_mut().zip(l.iter().zip(r.iter())).for_each(|(x, (a, b))| *x = (a + b) * 0.5),
                (_, 0) => side.copy_from_slice(&l[..frames]),
                (_, 1) => side.copy_from_slice(&r[..frames]),
                _ => side.fill(0.0),
            }
        }
        self.in_ptrs.clear();
        self.in_ptrs.extend(self.input.iter_mut().map(|s| s.as_mut_ptr()));
        self.in_ptrs.extend(self.key.ready().iter().copied());
        self.out_ptrs.clear();
        for side in &mut self.output {
            side.fill(0.0);
            self.out_ptrs.push(side.as_mut_ptr());
        }
        let (pending, events) = (&self.pending, std::ptr::from_mut(&mut *self.events));
        let (ins_at, outs_at) = (self.in_ptrs.as_ptr(), self.out_ptrs.as_ptr());
        let has_events = !self.midi.is_empty();
        let done = instance.call(|e| {
            // SAFETY: the live copy.
            let (set, run) = unsafe { ((*e).set_parameter, (*e).process_replacing) };
            for c in pending {
                if let Some(set) = set.filter(|_| (c.id as usize) < instance.params.len() && c.value.is_finite()) {
                    // SAFETY: a parameter the copy has.
                    unsafe { set(e, c.id as i32, c.value.clamp(0.0, 1.0)) };
                }
            }
            if has_events {
                dispatch(e, PROCESS_EVENTS, 0, 0, events.cast(), 0.0);
            }
            // SAFETY: a buffer of `frames` for every input and output the copy has; all live
            // until the call returns, as do the events.
            run.inspect(|run| unsafe { run(e, ins_at, outs_at, frames as i32) });
            run.is_some()
        });
        AUDIO.with(|a| a.set(false));
        self.pending.clear();
        match done {
            Ok(true) if !self.output.is_empty() => {
                for (i, out) in [l, r].into_iter().enumerate() {
                    if let Some(side) = self.output.get(i).or_else(|| self.output.first()) {
                        out[..frames].copy_from_slice(&side[..frames]);
                    }
                }
            }
            // Stopped, or it makes no sound: an instrument is silent, an effect passes through.
            _ => {
                if self.instrument {
                    l.fill(0.0);
                    r.fill(0.0);
                }
            }
        }
    }

    fn silence(&mut self) {
        let Some(instance) = self.instance.as_ref() else { return };
        self.hush = true;
        if self.processing {
            let _ = instance.call(|e| dispatch(e, STOP_PROCESS, 0, 0, std::ptr::null_mut(), 0.0));
            self.processing = false;
        }
    }

    fn latency(&self) -> usize {
        self.instance.as_ref().map_or(0, |i| i.late.load(Ordering::Acquire) as usize)
    }

    fn late(&self) -> Option<Arc<AtomicU32>> {
        self.instance.as_ref().map(|i| i.late.clone())
    }

    fn for_file(&self) -> Option<Box<dyn FnOnce() + Send>> {
        let instance = self.instance.clone()?;
        Some(Box::new(move || instance.data.for_file.store(true, Ordering::Release)))
    }

    fn save(&mut self) -> Option<Vec<u8>> {
        self.saver().and_then(|read| read())
    }

    fn saver(&self) -> Option<Saver> {
        let instance = self.instance.clone()?;
        Some(Box::new(move || main_thread::run(move || instance.save()).ok().flatten()))
    }

    fn handle(&self) -> u64 {
        self.handle
    }

    fn takes_key(&self) -> bool {
        !self.instrument && self.key.channels() > 0
    }

    fn key(&mut self, l: &[f32], r: &[f32]) {
        self.key.hand(l, r);
    }

    fn params(&self) -> Vec<Param> {
        self.instance.as_ref().map_or_else(Vec::new, |i| i.params.clone())
    }

    fn automate(&mut self, changes: &[Change]) {
        self.pending.clear();
        let room = self.pending.capacity();
        self.pending.extend(changes.iter().take(room).copied());
    }
}

impl Drop for Vst2 {
    fn drop(&mut self) {
        if let Some(instance) = self.instance.take() {
            main_thread::retire(self.made, instance, |instance| instance.close_editor());
        }
    }
}

