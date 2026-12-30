//! Direct access to a script's memory, following the layouts in Pawn's `amx.h`.
//!
//! Every function needs a pointer to an AMX the server has initialised and not yet freed.

use std::ffi::CStr;
use std::slice;

use samp_sdk::raw::functions::AmxNative;
use samp_sdk::raw::types::{AMX, AMX_HEADER};

pub type ExecFn = extern "C" fn(*mut AMX, *mut i32, i32) -> i32;

pub const MAIN: i32 = -1;
pub const CONTINUE: i32 = -2;

unsafe fn header(amx: *mut AMX) -> AMX_HEADER {
    unsafe { (*amx).base.cast::<AMX_HEADER>().read_unaligned() }
}

/// Address 0 of the script: globals first, then the heap growing up and the stack growing down.
unsafe fn data(amx: *mut AMX) -> *mut u8 {
    unsafe {
        if (*amx).data.is_null() {
            (*amx).base.add(header(amx).dat as usize)
        } else {
            (*amx).data
        }
    }
}

unsafe fn read_cells(amx: *mut AMX, from: i32, to: i32) -> Vec<i32> {
    unsafe {
        let data = data(amx);
        (from..to)
            .step_by(4)
            .map(|at| data.add(at as usize).cast::<i32>().read_unaligned())
            .collect()
    }
}

unsafe fn write_cells(amx: *mut AMX, at: i32, cells: &[i32]) {
    unsafe {
        let start = data(amx).add(at as usize).cast::<i32>();
        for (i, cell) in cells.iter().enumerate() {
            start.add(i).write_unaligned(*cell);
        }
    }
}

pub unsafe fn heap_start(amx: *mut AMX) -> i32 {
    unsafe { (*amx).hlw }
}

/// Everything on the heap. When the server makes a call, that is the arrays it passes.
pub unsafe fn heap(amx: *mut AMX) -> Vec<i32> {
    unsafe { read_cells(amx, (*amx).hlw, (*amx).hea) }
}

/// The arguments pushed for the call that is about to run.
pub unsafe fn args(amx: *mut AMX) -> Vec<i32> {
    unsafe {
        let stk = (*amx).stk;
        read_cells(amx, stk, stk + (*amx).paramcount * 4)
    }
}

/// Takes the pushed arguments back off the stack, as `amx_Exec` would.
pub unsafe fn drop_args(amx: *mut AMX) {
    unsafe {
        (*amx).stk += (*amx).paramcount * 4;
        (*amx).paramcount = 0;
    }
}

/// Runs a public function with exactly this heap and these arguments.
/// `None` if they do not fit into the script's memory.
pub unsafe fn call(
    exec: impl FnOnce(*mut AMX, *mut i32, i32) -> i32,
    amx: *mut AMX,
    index: i32,
    args: &[i32],
    heap: &[i32],
) -> Option<(i32, i32)> {
    let mut result = 0;
    unsafe {
        if index == CONTINUE {
            return Some((exec(amx, &mut result, index), result));
        }
        let (hea, stk) = ((*amx).hea, (*amx).stk);
        let new_hea = (*amx).hlw + heap.len() as i32 * 4;
        let new_stk = stk - args.len() as i32 * 4;
        if new_hea >= new_stk {
            return None;
        }
        write_cells(amx, (*amx).hlw, heap);
        write_cells(amx, new_stk, args);
        (*amx).hea = new_hea;
        (*amx).stk = new_stk;
        (*amx).paramcount = args.len() as i32;
        let error = exec(amx, &mut result, index);
        // A sleeping script keeps its stack and heap until it is continued.
        if error != pawnreplay_core::AMX_ERR_SLEEP {
            (*amx).hea = hea;
            (*amx).stk = stk;
        }
        Some((error, result))
    }
}

/// Address and name of every entry in a function table that spans `from..to` in the header.
unsafe fn table(amx: *mut AMX, from: i32, to: i32) -> Vec<(*mut u32, String)> {
    unsafe {
        let base = (*amx).base;
        let size = header(amx).defsize as usize;
        (from as usize..to as usize)
            .step_by(size)
            .map(|at| {
                let entry = base.add(at);
                // Eight bytes: address and name offset. Older files keep the name inline.
                let name = if size == 8 {
                    base.add(entry.add(4).cast::<u32>().read_unaligned() as usize)
                } else {
                    entry.add(4)
                };
                let name = CStr::from_ptr(name.cast()).to_string_lossy().into_owned();
                (entry.cast(), name)
            })
            .collect()
    }
}

pub unsafe fn publics(amx: *mut AMX) -> Vec<String> {
    unsafe {
        let header = header(amx);
        let entries = table(amx, header.publics, header.natives);
        entries.into_iter().map(|(_, name)| name).collect()
    }
}

/// Points native `name` at `hook`. Returns the original, or `None` if the script does not use
/// the native or the server does not have it.
pub unsafe fn hook_native(amx: *mut AMX, name: &str, hook: AmxNative) -> Option<AmxNative> {
    unsafe {
        let header = header(amx);
        let entries = table(amx, header.natives, header.libraries);
        let (entry, _) = entries.into_iter().find(|(_, n)| n == name)?;
        let original = entry.read_unaligned();
        if original == 0 {
            return None;
        }
        entry.write_unaligned(hook as usize as u32);
        Some(std::mem::transmute::<usize, AmxNative>(original as usize))
    }
}

/// Identifies the compiled script: section sizes, public names and initial data. Only valid
/// before the script first runs. The code is left out because the VM rewrites it on loading.
pub unsafe fn fingerprint(amx: *mut AMX) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut add = |bytes: &[u8]| {
        for byte in bytes {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    unsafe {
        let h = header(amx);
        for value in [h.size, h.cod, h.dat, h.hea, h.stp, h.cip] {
            add(&value.to_le_bytes());
        }
        for name in publics(amx) {
            add(name.as_bytes());
            add(&[0]);
        }
        add(slice::from_raw_parts(data(amx), (h.hea - h.dat) as usize));
    }
    format!("{hash:016x}")
}
