//! ONNX Runtime and DirectML, called through their C interface: the only place that knows them. Their
//! libraries are loaded while running, from where they were downloaded.

#[cfg(not(windows))]
pub use other::Runtime;
#[cfg(windows)]
pub use windows::Runtime;

/// Why a request failed, and whether the graphics card is gone with it.
pub struct Failure {
    pub why: String,
    pub lost: bool,
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        // The errors of DirectX after which nothing works any more: card removed, hung, reset, or
        // failed inside its driver.
        let lost = ["887A0005", "887A0006", "887A0007", "887A0020"].iter().any(|code| why.to_uppercase().contains(code));
        Failure { why, lost }
    }
}

#[cfg(not(windows))]
mod other {
    use std::path::Path;

    use super::Failure;
    use crate::tensor::Memory;
    use crate::wire::{About, Answer, Given};

    pub enum Runtime {}

    impl Runtime {
        pub fn open(_: &Path, _: bool) -> Result<Runtime, String> {
            Err("the AI engine only runs on Windows for now".into())
        }

        pub fn about(&self) -> About {
            match *self {}
        }

        pub fn stopper(&self) -> impl Fn() + Send + 'static {
            || ()
        }

        pub fn get_ready(&mut self) {}

        pub fn load(&mut self, _: &Path, _: Option<String>) -> Result<Answer, Failure> {
            match *self {}
        }

        pub fn run(&mut self, _: usize, _: &[(String, Given)], _: &mut [Memory], _: &[(String, bool)], _: &mut dyn FnMut(&Answer, &[&[u8]])) -> Result<(), Failure> {
            match *self {}
        }

        pub fn forget(&mut self, _: Option<&[u64]>) {}
    }
}

#[cfg(windows)]
mod windows {
    use std::collections::HashMap;
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};

    use super::Failure;
    use crate::adapters;
    use crate::system::{Library, wide};
    use crate::tensor::{Kind, Memory};
    use crate::packed::unpack;
    use crate::wire::{About, Answer, Gave, Given, Port};

    /// See [`Runtime::loses`].
    const LOSES: &str = "RUSTYVEG_AI_LOSES";

    /// Anything of ONNX Runtime: it only gives pointers.
    type Thing = *mut c_void;

    /// The version of the interface asked for: the libraries downloaded have it.
    const VERSION: u32 = 24;

    // Places in the table of functions (`OrtApi`), which only ever grows at its end.
    const GET_ERROR_MESSAGE: usize = 2;
    const CREATE_ENV: usize = 3;
    const DISABLE_TELEMETRY: usize = 6;
    const CREATE_SESSION: usize = 7;
    const CREATE_SESSION_FROM_MEMORY: usize = 8;
    const CREATE_SESSION_OPTIONS: usize = 10;
    const DISABLE_MEM_PATTERN: usize = 17;
    const DISABLE_CPU_ARENA: usize = 19;
    const SET_LOG_SEVERITY: usize = 22;
    const SET_THREADS: usize = 24;
    const INPUT_COUNT: usize = 30;
    const OUTPUT_COUNT: usize = 31;
    const INPUT_TYPE: usize = 33;
    const OUTPUT_TYPE: usize = 34;
    const INPUT_NAME: usize = 36;
    const OUTPUT_NAME: usize = 37;
    const CREATE_RUN_OPTIONS: usize = 39;
    const SET_TERMINATE: usize = 46;
    const UNSET_TERMINATE: usize = 47;
    const CREATE_TENSOR: usize = 49;
    const TENSOR_DATA: usize = 51;
    const TENSOR_INFO: usize = 55;
    const ELEMENT_TYPE: usize = 60;
    const DIMENSIONS_COUNT: usize = 61;
    const DIMENSIONS: usize = 62;
    const TYPE_AND_SHAPE: usize = 65;
    const CREATE_MEMORY_INFO: usize = 68;
    const CREATE_CPU_MEMORY_INFO: usize = 69;
    const ALLOCATOR_FREE: usize = 76;
    const DEFAULT_ALLOCATOR: usize = 78;
    const RELEASE_STATUS: usize = 93;
    const RELEASE_VALUE: usize = 96;
    const RELEASE_TYPE_INFO: usize = 98;
    const RELEASE_TENSOR_INFO: usize = 99;
    const RUN_WITH_BINDING: usize = 133;
    const CREATE_BINDING: usize = 134;
    const RELEASE_BINDING: usize = 135;
    const BIND_INPUT: usize = 136;
    const BIND_OUTPUT_TO: usize = 138;
    const BOUND_OUTPUTS: usize = 140;
    const PROVIDER_API: usize = 195;

    const ERRORS_ONLY: i32 = 3;

    #[derive(Clone, Copy)]
    struct Api(*const *const c_void);

    /// Calls function number `$at` of the table, of the arguments given with their types: its error, if
    /// it has one.
    macro_rules! call {
        ($api:expr, $at:expr $(, $v:expr => $t:ty)*) => {{
            // SAFETY: the place and the types are those of `onnxruntime_c_api.h`, checked against its
            // own assertions; the pointers come from it, or live until the call returns.
            unsafe {
                let f: unsafe extern "system" fn($($t),*) -> Thing = $api.function($at);
                let status = f($($v),*);
                $api.check(status)
            }
        }};
    }

    impl Api {
        unsafe fn function<F: Copy>(self, at: usize) -> F {
            const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
            // SAFETY: left to the caller, who gives a place of the table and the shape of what is there.
            unsafe { std::mem::transmute_copy(&*self.0.add(at)) }
        }

        unsafe fn check(self, status: Thing) -> Result<(), String> {
            if status.is_null() {
                return Ok(());
            }
            // SAFETY: a status is read, then given back, once.
            unsafe {
                let message: unsafe extern "system" fn(Thing) -> *const c_char = self.function(GET_ERROR_MESSAGE);
                let text = CStr::from_ptr(message(status)).to_string_lossy().trim().to_owned();
                self.release(RELEASE_STATUS, status);
                Err(text)
            }
        }

        fn release(self, at: usize, thing: Thing) {
            // SAFETY: every `Release…` has this shape; each thing is given back once, by its owner.
            unsafe {
                let f: unsafe extern "system" fn(Thing) = self.function(at);
                f(thing);
            }
        }
    }

    /// Something to give back when it is no longer needed, by the function at that place.
    struct Owned(Api, usize, Thing);

    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.2.is_null() {
                self.0.release(self.1, self.2);
            }
        }
    }

    struct Model {
        path: PathBuf,
        part: Option<String>,
        session: Thing,
        inputs: Vec<Port>,
        outputs: Vec<Port>,
    }

    pub struct Runtime {
        api: Api,
        env: Thing,
        /// One for all the models: they then share the queue of the graphics card, so that what one
        /// writes is there when the next one reads it.
        options: Thing,
        run: Thing,
        allocator: Thing,
        /// Where numbers are: in the computer's memory, and in that of the graphics card if there is one.
        here: Thing,
        there: Thing,
        models: Vec<Model>,
        /// The last file several models were read from, for the next ones: until the work is over.
        file: Option<(PathBuf, Vec<u8>)>,
        kept: HashMap<u64, Owned>,
        count: u64,
        about: About,
        /// The card it works on.
        card: Option<adapters::Card>,
        /// For the tests: the card is lost during a run if this file is there, which it takes away.
        loses: Option<PathBuf>,
    }

    fn kind_of(element: i32) -> Option<Kind> {
        Some(match element {
            1 => Kind::F32,
            2 => Kind::U8,
            6 => Kind::I32,
            7 => Kind::I64,
            9 => Kind::Bool,
            10 => Kind::F16,
            _ => return None,
        })
    }

    fn element_of(kind: Kind) -> i32 {
        match kind {
            Kind::F32 => 1,
            Kind::U8 => 2,
            Kind::I32 => 6,
            Kind::I64 => 7,
            Kind::Bool => 9,
            Kind::F16 => 10,
        }
    }

    impl Runtime {
        /// The libraries of `folder`, on the graphics card or on the processor.
        pub fn open(folder: &Path, card: bool) -> Result<Runtime, String> {
            let open = |name: &str| Library::open(&folder.join(name)).map_err(|e| format!("{name}: {e}"));
            // First: Windows has an older one under the same name, which would be taken otherwise.
            open("DirectML.dll")?;
            let library = open("onnxruntime.dll")?;
            let base = library.function(c"OrtGetApiBase").ok_or("onnxruntime.dll: not the expected library")?;
            // SAFETY: the one function the library promises to keep, and the two of what it gives.
            let (table, version) = unsafe {
                let base: unsafe extern "system" fn() -> *const [*const c_void; 2] = std::mem::transmute(base);
                let [api, version] = *base();
                let api: unsafe extern "system" fn(u32) -> *const *const c_void = std::mem::transmute(api);
                let version: unsafe extern "system" fn() -> *const c_char = std::mem::transmute(version);
                (api(VERSION), CStr::from_ptr(version()).to_string_lossy().into_owned())
            };
            if table.is_null() {
                return Err(format!("onnxruntime.dll: version {version} is too old"));
            }
            let api = Api(table);
            let (mut env, mut options, mut run, mut allocator, mut here) = (null_mut(), null_mut(), null_mut(), null_mut(), null_mut());
            call!(api, CREATE_ENV, ERRORS_ONLY => i32, c"rustyveg".as_ptr() => *const c_char, &mut env => *mut Thing)?;
            // Nothing leaves this computer, not even how the library is used.
            call!(api, DISABLE_TELEMETRY, env => Thing)?;
            call!(api, CREATE_SESSION_OPTIONS, &mut options => *mut Thing)?;
            call!(api, SET_LOG_SEVERITY, options => Thing, ERRORS_ONLY => i32)?;
            call!(api, CREATE_RUN_OPTIONS, &mut run => *mut Thing)?;
            call!(api, DEFAULT_ALLOCATOR, &mut allocator => *mut Thing)?;
            call!(api, CREATE_CPU_MEMORY_INFO, 0 => i32, 0 => i32, &mut here => *mut Thing)?;
            let mut there = here;
            let mut about = About { version, ..About::default() };
            let mut on = None;
            if card {
                let adapter = adapters::best().ok_or("no graphics card")?;
                // DirectML asks for this.
                call!(api, DISABLE_MEM_PATTERN, options => Thing)?;
                let mut dml: *const *const c_void = null();
                call!(api, PROVIDER_API, c"DML".as_ptr() => *const c_char, VERSION => u32, &mut dml => *mut *const *const c_void)?;
                // SAFETY: `SessionOptionsAppendExecutionProvider_DML`, the first function of its own table;
                // its errors are read as the others.
                unsafe {
                    let append: unsafe extern "system" fn(Thing, i32) -> Thing = Api(dml).function(0);
                    api.check(append(options, adapter.index)).map_err(|e| format!("{}: {e}", adapter.name))?;
                }
                call!(api, CREATE_MEMORY_INFO, c"DML".as_ptr() => *const c_char, 0 => i32, 0 => i32, 0 => i32, &mut there => *mut Thing)?;
                on = adapters::Card::open(adapter.index);
                (about.card, about.memory) = (Some(adapter.name), adapter.memory);
            } else {
                // Half of it: the editor needs the rest.
                let threads = std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2));
                call!(api, SET_THREADS, options => Thing, threads as i32 => i32)?;
                // It would hold twice the memory each time it needs more, and never give it back.
                call!(api, DISABLE_CPU_ARENA, options => Thing)?;
            }
            Ok(Runtime { api, env, options, run, allocator, here, there, models: Vec::new(), file: None, kept: HashMap::new(), count: 0, about, card: on, loses: std::env::var_os(LOSES).map(PathBuf::from) })
        }

        pub fn about(&self) -> About {
            self.about.clone()
        }

        /// What stops the model being run, from another thread.
        pub fn stopper(&self) -> impl Fn() + Send + 'static {
            struct Shared(Api, usize);
            let shared = Shared(self.api, self.run as usize);
            // SAFETY: the table is constant; the options live as long as the program, and stopping is
            // meant to be asked from another thread.
            unsafe impl Send for Shared {}
            move || {
                let s = &shared;
                let _ = call!(s.0, SET_TERMINATE, s.1 as Thing => Thing);
            }
        }

        /// Before each request: what stopped the last one does not stop the next.
        pub fn get_ready(&mut self) {
            let _ = call!(self.api, UNSET_TERMINATE, self.run => Thing);
        }

        fn ports(&self, session: Thing, count: usize, name: usize, kind: usize) -> Result<Vec<Port>, String> {
            let mut n = 0usize;
            call!(self.api, count, session => Thing, &mut n => *mut usize)?;
            (0..n).map(|i| {
                let mut text: *mut c_char = null_mut();
                call!(self.api, name, session => Thing, i => usize, self.allocator => Thing, &mut text => *mut *mut c_char)?;
                // SAFETY: a zero-terminated name, copied before it is given back.
                let port = unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned();
                call!(self.api, ALLOCATOR_FREE, self.allocator => Thing, text.cast() => Thing)?;
                let mut info = Owned(self.api, RELEASE_TYPE_INFO, null_mut());
                call!(self.api, kind, session => Thing, i => usize, &mut info.2 => *mut Thing)?;
                let mut tensor: Thing = null_mut();
                call!(self.api, TENSOR_INFO, info.2 => Thing, &mut tensor => *mut Thing)?;
                let (kind, shape) = if tensor.is_null() { (None, Vec::new()) } else { self.shape(tensor)? };
                Ok(Port { name: port, kind, shape: shape.into_iter().map(|side| usize::try_from(side).ok()).collect() })
            }).collect()
        }

        fn shape(&self, info: Thing) -> Result<(Option<Kind>, Vec<i64>), String> {
            let (mut element, mut n) = (0i32, 0usize);
            call!(self.api, ELEMENT_TYPE, info => Thing, &mut element => *mut i32)?;
            call!(self.api, DIMENSIONS_COUNT, info => Thing, &mut n => *mut usize)?;
            let mut sides = vec![0i64; n];
            call!(self.api, DIMENSIONS, info => Thing, sides.as_mut_ptr() => *mut i64, n => usize)?;
            Ok((kind_of(element), sides))
        }

        /// Reads a model, unless it is there already.
        pub fn load(&mut self, path: &Path, part: Option<String>) -> Result<Answer, Failure> {
            let known = self.models.iter().position(|m| m.path == path && m.part == part);
            let model = match known {
                Some(i) => i,
                None => {
                    let mut session = null_mut();
                    match &part {
                        None => call!(self.api, CREATE_SESSION, self.env => Thing, wide(path).as_ptr() => *const u16, self.options => Thing, &mut session => *mut Thing)?,
                        Some(part) => {
                            if self.file.as_ref().is_none_or(|f| f.0 != path) {
                                let file = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
                                self.file = Some((path.to_owned(), file));
                            }
                            let model = self.file.as_ref().map_or_else(|| Err(String::new()), |f| unpack(&f.1, part, self.about.card.is_some()))?;
                            // It copies what it needs of these bytes.
                            call!(self.api, CREATE_SESSION_FROM_MEMORY, self.env => Thing, model.as_ptr() => *const u8, model.len() => usize, self.options => Thing, &mut session => *mut Thing).map_err(|e| format!("{part}: {e}"))?;
                        }
                    }
                    let inputs = self.ports(session, INPUT_COUNT, INPUT_NAME, INPUT_TYPE)?;
                    let outputs = self.ports(session, OUTPUT_COUNT, OUTPUT_NAME, OUTPUT_TYPE)?;
                    self.models.push(Model { path: path.to_owned(), part, session, inputs, outputs });
                    self.models.len() - 1
                }
            };
            let m = &self.models[model];
            Ok(Answer::Loaded { model, inputs: m.inputs.clone(), outputs: m.outputs.clone() })
        }

        /// Runs a model once: what it gives.
        fn once(&self, session: Thing, binding: Thing) -> Result<Vec<Owned>, Failure> {
            let api = self.api;
            let ran = call!(api, RUN_WITH_BINDING, session => Thing, self.run => Thing, binding => Thing);
            // It is not always said otherwise.
            if let Some(why) = self.card.as_ref().and_then(adapters::Card::trouble) {
                return Err(Failure { why: format!("the graphics card was reset (0x{why:08X})"), lost: true });
            }
            ran?;
            let (mut list, mut n): (*mut Thing, usize) = (null_mut(), 0);
            call!(api, BOUND_OUTPUTS, binding => Thing, self.allocator => Thing, &mut list => *mut *mut Thing, &mut n => *mut usize)?;
            // SAFETY: a list of that many values, which become ours; it is copied, then given back.
            let values = (0..n).map(|i| Owned(api, RELEASE_VALUE, unsafe { *list.add(i) })).collect();
            call!(api, ALLOCATOR_FREE, self.allocator => Thing, list.cast() => Thing)?;
            Ok(values)
        }

        /// The kind and the sides of a value.
        fn about_value(&self, value: &Owned) -> Result<(Option<Kind>, Vec<usize>), String> {
            let mut info = Owned(self.api, RELEASE_TENSOR_INFO, null_mut());
            call!(self.api, TYPE_AND_SHAPE, value.2 => Thing, &mut info.2 => *mut Thing)?;
            let (kind, sides) = self.shape(info.2)?;
            Ok((kind, sides.iter().map(|&s| s as usize).collect()))
        }

        /// The numbers of a value that is in the computer's memory.
        fn numbers<'a>(&self, value: &'a Owned, kind: Kind, shape: &[usize]) -> Result<&'a [u8], String> {
            let bytes = kind.bytes() * shape.iter().product::<usize>();
            if bytes == 0 {
                return Ok(&[]);
            }
            let mut data: Thing = null_mut();
            call!(self.api, TENSOR_DATA, value.2 => Thing, &mut data => *mut Thing)?;
            // SAFETY: that many bytes, which stay there until the value is released.
            Ok(unsafe { std::slice::from_raw_parts(data.cast(), bytes) })
        }

        /// Whether all the numbers of a value are zeros.
        fn is_nothing(&self, value: &Owned) -> bool {
            let numbers = self.about_value(value).and_then(|(kind, shape)| kind.map_or(Ok(&[][..]), |k| self.numbers(value, k, &shape)));
            numbers.is_ok_and(|n| !n.is_empty() && n.iter().all(|b| *b == 0))
        }

        /// Runs a model, and gives its answer to `answer`, with the numbers that go back.
        pub fn run(&mut self, model: usize, inputs: &[(String, Given)], sent: &mut [Memory], outputs: &[(String, bool)], answer: &mut dyn FnMut(&Answer, &[&[u8]])) -> Result<(), Failure> {
            let api = self.api;
            let session = self.models.get(model).ok_or_else(|| format!("no model {model}"))?.session;
            let text = |s: &str| CString::new(s).map_err(|e| e.to_string());
            // Released in the reverse order: the binding first, then what it is given.
            let mut held = Vec::new();
            let mut binding = Owned(api, RELEASE_BINDING, null_mut());
            call!(api, CREATE_BINDING, session => Thing, &mut binding.2 => *mut Thing)?;
            let mut sent = sent.iter_mut();
            for (name, given) in inputs {
                let value = match given {
                    Given::Kept(id) => self.kept.get(id).ok_or_else(|| format!("{name}: nothing kept under {id}"))?.2,
                    Given::Sent(kind, shape) => {
                        let data = sent.next().ok_or_else(|| format!("{name}: not sent"))?;
                        let sides: Vec<i64> = shape.iter().map(|&s| s as i64).collect();
                        let mut value = Owned(api, RELEASE_VALUE, null_mut());
                        call!(api, CREATE_TENSOR, self.here => Thing, data.bytes_mut().as_mut_ptr().cast() => Thing, data.len() => usize, sides.as_ptr() => *const i64, sides.len() => usize, element_of(*kind) => i32, &mut value.2 => *mut Thing)?;
                        held.push(value);
                        held[held.len() - 1].2
                    }
                };
                call!(api, BIND_INPUT, binding.2 => Thing, text(name)?.as_ptr() => *const c_char, value => Thing)?;
            }
            for (name, keep) in outputs {
                call!(api, BIND_OUTPUT_TO, binding.2 => Thing, text(name)?.as_ptr() => *const c_char, if *keep { self.there } else { self.here } => Thing)?;
            }
            if let Some(card) = self.card.as_ref().filter(|_| self.loses.as_ref().is_some_and(|f| std::fs::remove_file(f).is_ok())) {
                card.lose();
            }
            let mut values = self.once(session, binding.2)?;
            // A card that was reset can answer zeros, and say that all went well: it is asked once more.
            if self.card.is_some() && outputs.iter().zip(&values).any(|((_, keep), v)| !*keep && self.is_nothing(v)) {
                values = self.once(session, binding.2)?;
            }
            let mut back: Vec<&[u8]> = Vec::new();
            let mut gave = Vec::new();
            let mut stay = Vec::new();
            for (value, (name, keep)) in values.iter().zip(outputs) {
                let (kind, shape) = self.about_value(value)?;
                let kind = kind.ok_or_else(|| format!("{name}: numbers of an unknown kind"))?;
                if *keep {
                    self.count += 1;
                    gave.push(Gave::Kept(self.count, kind, shape));
                    stay.push(self.count);
                } else {
                    back.push(self.numbers(value, kind, &shape)?);
                    gave.push(Gave::Sent(kind, shape));
                }
            }
            answer(&Answer::Ran(gave), &back);
            let kept = values.into_iter().zip(outputs).filter(|(_, (_, keep))| *keep).map(|(value, _)| value);
            self.kept.extend(stay.into_iter().zip(kept));
            Ok(())
        }

        /// Lets go of what was kept under these numbers, or of everything.
        pub fn forget(&mut self, ids: Option<&[u64]>) {
            match ids {
                Some(ids) => ids.iter().for_each(|id| drop(self.kept.remove(id))),
                None => {
                    self.kept.clear();
                    self.file = None;
                }
            }
        }
    }
}
