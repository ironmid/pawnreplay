//! Direct AMX access: reading call arguments, public and native names, and native table
//! patching. These follow the layouts in `amx/amx.h` from open.mp's compiler.

use std::ffi::{CStr, c_char};
use std::ptr::{addr_of, addr_of_mut, read_unaligned, write_unaligned};

use samp_sdk::raw::types::{AMX, AMX_HEADER};

/// Pointers into the VM must all be valid; callers only pass live ones from the server.
pub unsafe fn header(amx: *mut AMX) -> AMX_HEADER {
    unsafe {
        let base = read_unaligned(addr_of!((*amx).base));
        read_unaligned(cast_header(base))
    }
}

unsafe fn cast_header(base: *mut u8) -> *const AMX_HEADER {
    base.cast()
}

unsafe fn base(amx: *mut AMX) -> *mut u8 {
    unsafe { read_unaligned(addr_of!((*amx).base)) }
}

/// Start of the script's data/stack/heap memory.
pub unsafe fn data(amx: *mut AMX) -> *mut u8 {
    unsafe {
        let data = read_unaligned(addr_of!((*amx).data));
        if data.is_null() {
            let hdr = header(amx);
            base(amx).add(hdr.dat as usize)
        } else {
            data
        }
    }
}

pub unsafe fn stp(amx: *mut AMX) -> usize {
    unsafe { read_unaligned(addr_of!((*amx).stp)) as usize }
}

/// Arguments pushed just before `amx_Exec`: `paramcount` cells starting at `stk`.
/// The stack grows down, and the first argument sits at the lowest address.
pub unsafe fn args(amx: *mut AMX) -> Vec<i32> {
    unsafe {
        let paramcount = read_unaligned(addr_of!((*amx).paramcount));
        let stk = read_unaligned(addr_of!((*amx).stk));
        let count = usize::try_from(paramcount).unwrap_or(0).min(64);
        if count == 0 {
            return Vec::new();
        }
        let total = stp(amx);
        let start = usize::try_from(stk).unwrap_or(usize::MAX);
        let end = match start.checked_add(count * 4) {
            Some(end) if end <= total => end,
            _ => return Vec::new(),
        };
        let data = data(amx);
        (start..end)
            .step_by(4)
            .map(|offset| read_unaligned(data.add(offset).cast::<i32>()))
            .collect()
    }
}

/// Tells the VM the pushed arguments are gone (used when a live callback is skipped).
pub unsafe fn consume_args(amx: *mut AMX) {
    unsafe {
        let paramcount = read_unaligned(addr_of!((*amx).paramcount));
        if paramcount <= 0 {
            return;
        }
        let stk = read_unaligned(addr_of!((*amx).stk));
        write_unaligned(addr_of_mut!((*amx).stk), stk + paramcount * 4);
        write_unaligned(addr_of_mut!((*amx).paramcount), 0);
    }
}

/// Reads an unpacked Pawn string stored at the AMX address `addr`.
pub unsafe fn string(amx: *mut AMX, addr: i32, limit: usize) -> Option<String> {
    unsafe {
        let start = usize::try_from(addr).ok()?;
        let total = stp(amx);
        if start >= total {
            return None;
        }
        let data = data(amx);
        let mut text = String::new();
        let mut offset = start;
        for _ in 0..limit {
            if offset + 4 > total {
                return None;
            }
            let cell = read_unaligned(data.add(offset).cast::<i32>());
            if cell == 0 {
                return Some(text);
            }
            let ch = u32::try_from(cell)
                .ok()
                .and_then(char::from_u32)
                .or_else(|| {
                    // Some code pages pack a byte per cell; showing the low byte is
                    // better than losing the whole argument.
                    u8::try_from(cell).ok().map(char::from)
                })?;
            text.push(ch);
            offset += 4;
        }
        None
    }
}

/// Whether a cell looks like a pointer to a non-empty printable AMX string.
pub unsafe fn looks_like_string(amx: *mut AMX, cell: i32) -> bool {
    if cell <= 0 || cell % 4 != 0 {
        return false;
    }
    let Some(text) = (unsafe { string(amx, cell, 128) }) else {
        return false;
    };
    !text.is_empty() && text.chars().all(|c| !c.is_control())
}

/// Name of a public function by index, straight from the script's public table.
pub unsafe fn public_name(amx: *mut AMX, index: i32) -> Option<String> {
    let index = usize::try_from(index).ok()?;
    unsafe {
        let hdr = header(amx);
        let defsize = usize::try_from(hdr.defsize).ok()?;
        let count = (hdr.natives as usize - hdr.publics as usize) / defsize;
        if index >= count {
            return None;
        }
        entry_name(
            base(amx),
            &hdr,
            hdr.publics as usize + index * defsize,
            defsize,
        )
    }
}

/// Native table entries: name and current function pointer.
pub unsafe fn native_entry(amx: *mut AMX, wanted: &str) -> Option<(usize, i32)> {
    unsafe {
        let hdr = header(amx);
        let defsize = usize::try_from(hdr.defsize).ok()?;
        let count = (hdr.libraries as usize - hdr.natives as usize) / defsize;
        let base = base(amx);
        for i in 0..count {
            let at = hdr.natives as usize + i * defsize;
            let Some(name) = entry_name(base, &hdr, at, defsize) else {
                continue;
            };
            if name == wanted {
                let address = read_unaligned(base.add(at).cast::<u32>()) as i32;
                return Some((at, address));
            }
        }
        None
    }
}

unsafe fn entry_name(
    base: *mut u8,
    _hdr: &AMX_HEADER,
    at: usize,
    defsize: usize,
) -> Option<String> {
    unsafe {
        let nameofs = if defsize == 8 {
            read_unaligned(base.add(at + 4).cast::<u32>()) as usize
        } else {
            return {
                let ptr = base.add(at + 4).cast::<c_char>();
                Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
            };
        };
        if nameofs == 0 {
            return None;
        }
        let ptr = base.add(nameofs).cast::<c_char>();
        Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }
}

/// Points the script's native table entry at our function; returns the original pointer.
pub unsafe fn patch_native(amx: *mut AMX, name: &str, replacement: i32) -> Option<i32> {
    unsafe {
        let (at, original) = native_entry(amx, name)?;
        let base = base(amx);
        write_unaligned(base.add(at).cast::<u32>(), replacement as u32);
        Some(original)
    }
}
