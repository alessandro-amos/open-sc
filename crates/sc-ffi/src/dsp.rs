//! C-ABI exports for `crates/sc-wwise-dsp` (bit-exact Wwise Compressor, PeakLimiter, and Vorbis MDCT).
//!
//! Each entry point returns `0` when handled in Rust or non-zero ("declined") so the C++ wrapper
//! falls back cleanly to the lifted function on unsupported MXCSR or edge parameters.

use sc_wwise_dsp::{
    CompressorParams, CompressorState, GAIN_TABLE_LEN, LimiterParams, LimiterState, MdctTables,
    UnrollLap, compressor, ftz_from_mxcsr, limiter, mdct_backward, mdct_unroll_lap,
};

#[inline]
unsafe fn rd_u8(base: *const u8, off: usize) -> u8 {
    unsafe { *base.add(off) }
}
#[inline]
unsafe fn rd_u16(base: *const u8, off: usize) -> u16 {
    unsafe { (base.add(off) as *const u16).read_unaligned() }
}
#[inline]
unsafe fn rd_u32(base: *const u8, off: usize) -> u32 {
    unsafe { (base.add(off) as *const u32).read_unaligned() }
}
#[inline]
unsafe fn rd_u64(base: *const u8, off: usize) -> u64 {
    unsafe { (base.add(off) as *const u64).read_unaligned() }
}
#[inline]
unsafe fn rd_f32(base: *const u8, off: usize) -> f32 {
    f32::from_bits(unsafe { rd_u32(base, off) })
}
#[inline]
unsafe fn wr_u8(base: *mut u8, off: usize, v: u8) {
    unsafe { *base.add(off) = v };
}
#[inline]
unsafe fn wr_u32(base: *mut u8, off: usize, v: u32) {
    unsafe { (base.add(off) as *mut u32).write_unaligned(v) };
}
#[inline]
unsafe fn wr_f32(base: *mut u8, off: usize, v: f32) {
    unsafe { wr_u32(base, off, v.to_bits()) };
}

/// `CAkCompressorFX::ProcessLinked` (`0x100592a78`).
///
/// # Safety
/// Pointers must point to live guest `CAkCompressorFX`, `AkAudioBuffer`, `AkCompressorFXParams`,
/// and the 99-entry gain table at image offset `0xe1f520`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_ak_compressor_process_linked(
    this: *mut u8,
    buf: *mut u8,
    params_ptr: *const u8,
    gain_table: *const f32,
    mxcsr: u32,
) -> i32 {
    let Ok(ftz) = ftz_from_mxcsr(mxcsr) else {
        return 1;
    };
    if this.is_null() || buf.is_null() || params_ptr.is_null() || gain_table.is_null() {
        return 1;
    }
    unsafe {
        let p_data = rd_u64(buf, 0x00) as usize as *mut f32;
        let ch_mask = rd_u32(buf, 0x08);
        let max_frames = rd_u16(buf, 0x10) as usize;
        let valid_frames = rd_u16(buf, 0x12) as usize;
        let state_ptr = rd_u64(this, 0x38) as usize as *mut u8;
        if p_data.is_null() || state_ptr.is_null() || valid_frames > max_frames {
            return 1;
        }
        let mut st = CompressorState {
            channel_count: rd_u32(this, 0x24),
            sample_rate: rd_u32(this, 0x28),
            rms_coef: rd_f32(this, 0x30),
            env_db: rd_f32(state_ptr, 0x00),
            power: rd_f32(state_ptr, 0x04),
            cached_attack_s: rd_f32(this, 0x40),
            attack_coef: rd_f32(this, 0x44),
            cached_release_s: rd_f32(this, 0x48),
            release_coef: rd_f32(this, 0x4c),
            process_lfe: (rd_u8(this, 0x50) & 1) != 0,
        };
        let params = CompressorParams {
            threshold_db: rd_f32(params_ptr, 0x00),
            ratio: rd_f32(params_ptr, 0x04),
            attack_s: rd_f32(params_ptr, 0x08),
            release_s: rd_f32(params_ptr, 0x0c),
        };
        let nch = st.processed_channels(ch_mask) as usize;
        if nch == 0 || nch > 18 {
            return 1;
        }
        let mut ch_bufs: Vec<&mut [f32]> = Vec::with_capacity(nch);
        for c in 0..nch {
            ch_bufs.push(core::slice::from_raw_parts_mut(p_data.add(c * max_frames), valid_frames));
        }
        let table = core::slice::from_raw_parts(gain_table, GAIN_TABLE_LEN);
        if compressor::process_linked(&mut ch_bufs, ch_mask, valid_frames, &mut st, &params, table, ftz).is_err() {
            return 1;
        }
        wr_f32(state_ptr, 0x00, st.env_db);
        wr_f32(state_ptr, 0x04, st.power);
        wr_f32(this, 0x40, st.cached_attack_s);
        wr_f32(this, 0x44, st.attack_coef);
        wr_f32(this, 0x48, st.cached_release_s);
        wr_f32(this, 0x4c, st.release_coef);
        0
    }
}

/// `CAkPeakLimiterFX::ProcessLinked` (`0x100593e68`).
///
/// # Safety
/// Pointers must point to live guest `CAkPeakLimiterFX`, `AkAudioBuffer`, and the 99-entry gain
/// table at image offset `0xe1f6e0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_ak_peaklimiter_process_linked(
    this: *mut u8,
    buf: *mut u8,
    gain_table: *const f32,
    mxcsr: u32,
) -> i32 {
    let Ok(ftz) = ftz_from_mxcsr(mxcsr) else {
        return 1;
    };
    if this.is_null() || buf.is_null() || gain_table.is_null() {
        return 1;
    }
    unsafe {
        let p_data = rd_u64(buf, 0x00) as usize as *mut f32;
        let max_frames = rd_u16(buf, 0x10) as usize;
        let valid_frames = rd_u16(buf, 0x12) as usize;
        let params_ptr = rd_u64(this, 0x18) as usize as *const u8;
        let state_ptr = rd_u64(this, 0x40) as usize as *mut u8;
        let ring_ptr = rd_u64(this, 0x48) as usize as *mut f32;
        if p_data.is_null() || params_ptr.is_null() || state_ptr.is_null() || ring_ptr.is_null() || valid_frames > max_frames {
            return 1;
        }
        let mut st = LimiterState {
            channel_mask: rd_u32(this, 0x30),
            lookahead_frames: rd_u32(this, 0x3c),
            env_db: rd_f32(state_ptr, 0x00),
            peak: rd_f32(state_ptr, 0x04),
            hold: rd_u32(state_ptr, 0x08),
            ring_pos: rd_u32(this, 0x50),
            coef_falling: rd_f32(this, 0x5c),
            coef_rising: rd_f32(this, 0x60),
            first_buffer: (rd_u8(this, 0x64) & 1) != 0,
        };
        let nch = st.channel_count();
        let ring_len = nch.saturating_mul(st.lookahead_frames as usize);
        if nch == 0 || nch > 18 || ring_len == 0 {
            return 1;
        }
        let params = LimiterParams {
            threshold_db: rd_f32(params_ptr, 0x08),
            ratio: rd_f32(params_ptr, 0x0c),
        };
        let mut ch_bufs: Vec<&mut [f32]> = Vec::with_capacity(nch);
        for c in 0..nch {
            ch_bufs.push(core::slice::from_raw_parts_mut(p_data.add(c * max_frames), valid_frames));
        }
        let ring = core::slice::from_raw_parts_mut(ring_ptr, ring_len);
        let table = core::slice::from_raw_parts(gain_table, GAIN_TABLE_LEN);
        if limiter::process_linked(&mut ch_bufs, valid_frames, &mut st, &params, ring, table, ftz).is_err() {
            return 1;
        }
        wr_f32(state_ptr, 0x00, st.env_db);
        wr_f32(state_ptr, 0x04, st.peak);
        wr_u32(state_ptr, 0x08, st.hold);
        wr_u32(this, 0x50, st.ring_pos);
        let flags = rd_u8(this, 0x64);
        wr_u8(this, 0x64, if st.first_buffer { flags | 1 } else { flags & !1 });
        0
    }
}

/// `mdct_backward(int n, float *in)` (`0x10058d010`).
///
/// # Safety
/// `buf` must hold at least `n/2` floats; `sincos0`/`sincos1` must point to image offsets
/// `0xe0ba80` (>= 1026 floats) and `0xe0ca90` (>= 1024 floats).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_mdct_backward(
    n: i32,
    buf: *mut f32,
    sincos0: *const f32,
    sincos1: *const f32,
    mxcsr: u32,
) -> i32 {
    let Ok(ftz) = ftz_from_mxcsr(mxcsr) else {
        return 1;
    };
    if n < 64 || n > 8192 || buf.is_null() || sincos0.is_null() || sincos1.is_null() {
        return 1;
    }
    let n_u = n as usize;
    unsafe {
        let s0 = core::slice::from_raw_parts(sincos0, sc_wwise_dsp::mdct::SINCOS0_LEN);
        let s1 = core::slice::from_raw_parts(sincos1, sc_wwise_dsp::mdct::SINCOS1_LEN);
        let Ok(tables) = MdctTables::new(s0, s1) else {
            return 1;
        };
        let slice = core::slice::from_raw_parts_mut(buf, n_u / 2);
        if mdct_backward(n_u, slice, &tables, ftz).is_err() { 1 } else { 0 }
    }
}

/// `mdct_unroll_lap` (`0x10058dd00`).
///
/// # Safety
/// Buffer pointers must satisfy Tremor's `mdct_unroll_lap` length preconditions.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_mdct_unroll_lap(
    n0: i32,
    n1: i32,
    lw: i32,
    w: i32,
    inp: *const f32,
    right: *const f32,
    w0: *const f32,
    w1: *const f32,
    out: *mut i16,
    step: i32,
    start: i32,
    end: i32,
    mxcsr: u32,
) -> i32 {
    let Ok(ftz) = ftz_from_mxcsr(mxcsr) else {
        return 1;
    };
    if start >= end {
        return 0;
    }
    if n0 <= 0 || n1 <= 0 || step <= 0 || inp.is_null() || right.is_null() || w0.is_null() || w1.is_null() || out.is_null() {
        return 1;
    }
    let max_half = (n0.max(n1) as usize) / 2;
    let w0_len = (n0 as usize) / 2;
    let w1_len = (n1 as usize) / 2;
    let count = (end - start) as usize;
    let step_u = step as usize;
    let out_len = count.saturating_mul(step_u);
    unsafe {
        let args = UnrollLap {
            n0,
            n1,
            lw,
            w,
            input: core::slice::from_raw_parts(inp, max_half),
            right: core::slice::from_raw_parts(right, max_half),
            w0: core::slice::from_raw_parts(w0, w0_len),
            w1: core::slice::from_raw_parts(w1, w1_len),
            step: step_u,
            start,
            end,
        };
        let out_slice = core::slice::from_raw_parts_mut(out, out_len);
        if mdct_unroll_lap(&args, out_slice, ftz).is_err() { 1 } else { 0 }
    }
}
