//! Self-verifying ELF64 `.dynsym` + instruction-anchor SPP receive-tap patcher for Gen5W_L `vbtd`
//! (`vbtd-51` and EV6 `vbtd-63`).
//!
//! Resolves every patch site and call target directly from the stock ELF64 binary's own section
//! headers, `.dynsym`, `.rela.plt`, `.plt`, and instruction prologues, producing bit-for-bit
//! identical output to `build/iap2-bridge/mkpatch_mac.py` (`cave.s`) without requiring proprietary
//! firmware binaries to be redistributed or uploaded off the vehicle.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

/// Exact 817-byte `cave.s` machine-code template (`P0` is `0xC3` (`ret`) followed by these 817
/// bytes at `VBTSppReceivedDataCfm + 1`), with the ten 4-byte `rel32` call/jmp displacement slots
/// zeroed prior to relocation.
const CAVE_TEMPLATE: [u8; 817] = [
    0x66, 0x83, 0x3F, 0x03, 0x74, 0x1B, 0x66, 0x83, 0x3F, 0x04, 0x74, 0x76, 0x57, 0x0F, 0xB7, 0x57,
    0x06, 0x0F, 0xB7, 0x3F, 0x31, 0xF6, 0xE8, 0x4C, 0x02, 0x00, 0x00, 0x5F, 0xE9, 0x02, 0x01, 0x00,
    0x00, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xFB, 0xE8, 0xBB, 0x02, 0x00, 0x00, 0x48,
    0x85, 0xC0, 0x78, 0x43, 0x49, 0x89, 0xC0, 0x48, 0x89, 0x1C, 0x24, 0x48, 0xC7, 0x44, 0x24, 0x08,
    0x08, 0x00, 0x00, 0x00, 0x0F, 0xB7, 0x43, 0x04, 0x48, 0x8D, 0x44, 0x03, 0x08, 0x48, 0x89, 0x44,
    0x24, 0x10, 0x0F, 0xB7, 0x43, 0x02, 0x48, 0x89, 0x44, 0x24, 0x18, 0x4C, 0x89, 0xC7, 0x48, 0x89,
    0xE6, 0xBA, 0x02, 0x00, 0x00, 0x00, 0xB8, 0x14, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x4C, 0x89, 0xC7,
    0xB8, 0x03, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0xE9, 0xA1, 0x00,
    0x00, 0x00, 0x57, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x81, 0xEC, 0x38,
    0x04, 0x00, 0x00, 0x44, 0x0F, 0xB7, 0x67, 0x06, 0xBF, 0x04, 0x00, 0x00, 0x00, 0x31, 0xF6, 0x44,
    0x89, 0xE2, 0xE8, 0xC0, 0x01, 0x00, 0x00, 0xE8, 0x3E, 0x02, 0x00, 0x00, 0x49, 0x89, 0xC5, 0x66,
    0xC7, 0x44, 0x24, 0x24, 0x00, 0x00, 0x66, 0x44, 0x89, 0x64, 0x24, 0x26, 0x41, 0xBF, 0x40, 0x00,
    0x00, 0x00, 0x44, 0x89, 0xE7, 0x31, 0xF6, 0x48, 0x8D, 0x54, 0x24, 0x30, 0xB9, 0x00, 0x04, 0x00,
    0x00, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x85, 0xC0, 0x74, 0x1A, 0x41, 0x89, 0xC6, 0x66, 0xC7, 0x44,
    0x24, 0x20, 0x03, 0x00, 0x66, 0x44, 0x89, 0x74, 0x24, 0x22, 0xE8, 0xBF, 0x01, 0x00, 0x00, 0x41,
    0xFF, 0xCF, 0x75, 0xCE, 0x44, 0x89, 0xE7, 0xBE, 0x08, 0x00, 0x00, 0x00, 0x31, 0xD2, 0xE8, 0x00,
    0x00, 0x00, 0x00, 0x4D, 0x85, 0xED, 0x78, 0x0A, 0x4C, 0x89, 0xEF, 0xB8, 0x03, 0x00, 0x00, 0x00,
    0x0F, 0x05, 0x48, 0x81, 0xC4, 0x38, 0x04, 0x00, 0x00, 0x41, 0x5F, 0x41, 0x5E, 0x41, 0x5D, 0x41,
    0x5C, 0x5B, 0x5F, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0xE9, 0x00, 0x00, 0x00, 0x00, 0x53, 0x89,
    0xFB, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x84, 0xC0, 0x74, 0x69, 0x50, 0x48, 0x83, 0xEC, 0x08, 0x89,
    0xDF, 0xBE, 0x08, 0x00, 0x00, 0x00, 0x31, 0xD2, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x0F, 0xB6, 0xF0,
    0xBF, 0xF0, 0x00, 0x00, 0x00, 0x89, 0xDA, 0xE8, 0x0B, 0x01, 0x00, 0x00, 0x48, 0x8D, 0x3D, 0xBB,
    0x01, 0x00, 0x00, 0xBE, 0xC1, 0x00, 0x08, 0x00, 0xBA, 0xA4, 0x01, 0x00, 0x00, 0xB8, 0x02, 0x00,
    0x00, 0x00, 0x0F, 0x05, 0x48, 0x85, 0xC0, 0x78, 0x25, 0x48, 0x89, 0xC7, 0xB8, 0x03, 0x00, 0x00,
    0x00, 0x0F, 0x05, 0x48, 0x83, 0xEC, 0x10, 0x48, 0x89, 0xE7, 0x31, 0xF6, 0x48, 0x8D, 0x15, 0x12,
    0x00, 0x00, 0x00, 0x31, 0xC9, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x10, 0x48, 0x83,
    0xC4, 0x08, 0x58, 0x5B, 0xC3, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x81,
    0xEC, 0x10, 0x04, 0x00, 0x00, 0xBF, 0xF2, 0x00, 0x00, 0x00, 0x31, 0xF6, 0x31, 0xD2, 0xE8, 0xA4,
    0x00, 0x00, 0x00, 0x48, 0x8D, 0x3D, 0x45, 0x01, 0x00, 0x00, 0xBE, 0x00, 0x00, 0x08, 0x00, 0x31,
    0xD2, 0xB8, 0x02, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x48, 0x85, 0xC0, 0x79, 0x0C, 0xBF, 0x20, 0xA1,
    0x07, 0x00, 0xE8, 0x00, 0x00, 0x00, 0x00, 0xEB, 0xDA, 0x49, 0x89, 0xC4, 0x4C, 0x89, 0xE7, 0x48,
    0x89, 0xE6, 0xBA, 0x04, 0x04, 0x00, 0x00, 0x31, 0xC0, 0x0F, 0x05, 0x48, 0x85, 0xC0, 0x7E, 0x4E,
    0x48, 0x3D, 0x04, 0x04, 0x00, 0x00, 0x75, 0xE4, 0x44, 0x0F, 0xB7, 0x2C, 0x24, 0x44, 0x0F, 0xB7,
    0x74, 0x24, 0x02, 0x45, 0x85, 0xF6, 0x74, 0xD4, 0x41, 0x81, 0xFE, 0x00, 0x04, 0x00, 0x00, 0x77,
    0xCB, 0x44, 0x89, 0xEF, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x83, 0xF8, 0x06, 0x77, 0xBE, 0x89, 0xC7,
    0x48, 0x8D, 0x74, 0x24, 0x04, 0x44, 0x89, 0xF2, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x89, 0xC6, 0xBF,
    0xF1, 0x00, 0x00, 0x00, 0x44, 0x89, 0xEA, 0xE8, 0x1B, 0x00, 0x00, 0x00, 0xEB, 0x9E, 0x4C, 0x89,
    0xE7, 0xB8, 0x03, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xBF, 0x40, 0x0D, 0x03, 0x00, 0xE8, 0x00, 0x00,
    0x00, 0x00, 0xE9, 0x5C, 0xFF, 0xFF, 0xFF, 0x48, 0x83, 0xEC, 0x18, 0x66, 0x89, 0x3C, 0x24, 0x66,
    0xC7, 0x44, 0x24, 0x02, 0x00, 0x00, 0x66, 0x89, 0x74, 0x24, 0x04, 0x66, 0x89, 0x54, 0x24, 0x06,
    0xE8, 0x65, 0x00, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x78, 0x1F, 0x49, 0x89, 0xC0, 0x4C, 0x89, 0xC7,
    0x48, 0x89, 0xE6, 0xBA, 0x08, 0x00, 0x00, 0x00, 0xB8, 0x01, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x4C,
    0x89, 0xC7, 0xB8, 0x03, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x48, 0x83, 0xC4, 0x18, 0xC3, 0x4D, 0x85,
    0xED, 0x78, 0x36, 0x48, 0x8D, 0x44, 0x24, 0x28, 0x48, 0x89, 0x44, 0x24, 0x08, 0x48, 0xC7, 0x44,
    0x24, 0x10, 0x08, 0x00, 0x00, 0x00, 0x48, 0x8D, 0x44, 0x24, 0x38, 0x48, 0x89, 0x44, 0x24, 0x18,
    0x4C, 0x89, 0x74, 0x24, 0x20, 0x4C, 0x89, 0xEF, 0x48, 0x8D, 0x74, 0x24, 0x08, 0xBA, 0x02, 0x00,
    0x00, 0x00, 0xB8, 0x14, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xC3, 0x48, 0x8D, 0x3D, 0x0F, 0x00, 0x00,
    0x00, 0xBE, 0x01, 0x08, 0x08, 0x00, 0x31, 0xD2, 0xB8, 0x02, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xC3,
    0x2F, 0x72, 0x75, 0x6E, 0x2F, 0x69, 0x61, 0x70, 0x32, 0x62, 0x74, 0x2F, 0x72, 0x78, 0x00, 0x2F,
    0x72, 0x75, 0x6E, 0x2F, 0x69, 0x61, 0x70, 0x32, 0x62, 0x74, 0x2F, 0x74, 0x78, 0x00, 0x2F, 0x72,
    0x75, 0x6E, 0x2F, 0x69, 0x61, 0x70, 0x32, 0x62, 0x74, 0x2F, 0x74, 0x78, 0x6C, 0x6F, 0x63, 0x6B,
    0x00,
];

const OPEN_KICK_OFF: u64 = 302;
const HOOK_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55]; // push r15; push r14; push r13

#[derive(Clone, Copy)]
enum RelTarget {
    UipcOpen,
    UipcRead,
    UipcIoctl,
    SppSend,
    ConOfUipc,
    PthreadCreate,
    Usleep,
    Resume,
}

const CAVE_REL32_SLOTS: [(usize, RelTarget); 10] = [
    (210, RelTarget::UipcRead),
    (255, RelTarget::UipcIoctl),
    (298, RelTarget::Resume),
    (306, RelTarget::UipcOpen),
    (329, RelTarget::UipcIoctl),
    (406, RelTarget::PthreadCreate),
    (483, RelTarget::Usleep),
    (549, RelTarget::ConOfUipc),
    (569, RelTarget::SppSend),
    (606, RelTarget::Usleep),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchReport {
    pub stock_sha256: String,
    pub patched_sha256: String,
    pub rdcfm_va: u64,
    pub hook_va: u64,
    pub open_call_va: u64,
}

struct KnownTarget {
    label: &'static str,
    stock_sha256: &'static str,
    expected_patched_sha256: Option<&'static str>,
}

const KNOWN_TARGETS: &[KnownTarget] = &[
    KnownTarget {
        label: "vbtd-51 260128",
        stock_sha256: "55e21d077082e97f56fb113a1d3b216c0f2e63aa02fc4cd754a6593bc6cec9e0",
        expected_patched_sha256: Some("7be165556713dcd7529638a597fc735c0e28d00e1d689c388d4b8a397c8a91dc"),
    },
    KnownTarget {
        label: "vbtd-51 260820",
        stock_sha256: "36276845dce4d3ff0e7236d30b6e011762f57a3333e22708b37ada248b630b16",
        expected_patched_sha256: Some("20058e7f0c49842367907b760528464aaf7eb865ff65c893370c799b506a89d8"),
    },
    KnownTarget {
        label: "vbtd-63 260128",
        stock_sha256: "c56b68fdd35b16b95688ab54a48ffb9f18034d925c057e86f8b9fe304f8b26b9",
        expected_patched_sha256: Some("d5f692199a63c9374b47fa9a63c2277ef873d4b664c9c14cf62ec38d24478818"),
    },
    KnownTarget {
        label: "vbtd-63 260820",
        stock_sha256: "8de06ef7039c7d48c824419df20448e328525ef50f3ecd34b3bd348cbd5ae75b",
        expected_patched_sha256: None,
    },
];

pub fn verify_known_target(rep: &PatchReport, allow_unknown: bool) -> Result<&'static str, String> {
    if let Some(t) = KNOWN_TARGETS.iter().find(|t| t.stock_sha256 == rep.stock_sha256) {
        if let Some(want) = t.expected_patched_sha256 {
            if rep.patched_sha256 != want {
                return Err(format!(
                    "patched SHA-256 mismatch for {}: got {}, expected {want}",
                    t.label, rep.patched_sha256
                ));
            }
        }
        return Ok(t.label);
    }
    if allow_unknown {
        return Ok("unknown (allowed)");
    }
    Err(format!(
        "unrecognized stock vbtd SHA-256 {} (pass --allow-unknown for new firmware porting)",
        rep.stock_sha256
    ))
}

/// FIPS-180-4 SHA-256 digest as lowercase 64-char hex string.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let process_block = |h: &mut [u32; 8], blk: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([blk[4 * i], blk[4 * i + 1], blk[4 * i + 2], blk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    };

    let mut chunks = data.chunks_exact(64);
    for blk in &mut chunks {
        process_block(&mut h, blk.try_into().unwrap());
    }
    let rem = chunks.remainder();
    let bit_len = (data.len() as u64) * 8;
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total = if rem.len() < 56 { 64 } else { 128 };
    tail[total - 8..total].copy_from_slice(&bit_len.to_be_bytes());
    process_block(&mut h, tail[..64].try_into().unwrap());
    if total == 128 {
        process_block(&mut h, tail[64..128].try_into().unwrap());
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

fn rd_u16(b: &[u8], off: usize) -> Result<u16, String> {
    let s = b.get(off..off + 2).ok_or_else(|| format!("EOF reading u16 at {off:#x}"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn rd_u32(b: &[u8], off: usize) -> Result<u32, String> {
    let s = b.get(off..off + 4).ok_or_else(|| format!("EOF reading u32 at {off:#x}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn rd_i32(b: &[u8], off: usize) -> Result<i32, String> {
    let s = b.get(off..off + 4).ok_or_else(|| format!("EOF reading i32 at {off:#x}"))?;
    Ok(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn rd_u64(b: &[u8], off: usize) -> Result<u64, String> {
    let s = b.get(off..off + 8).ok_or_else(|| format!("EOF reading u64 at {off:#x}"))?;
    Ok(u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

fn cstr(tab: &[u8], off: usize) -> Result<&str, String> {
    let tail = tab.get(off..).ok_or_else(|| format!("string offset {off:#x} out of bounds"))?;
    let nul = tail.iter().position(|&c| c == 0).ok_or_else(|| format!("unterminated string at {off:#x}"))?;
    std::str::from_utf8(&tail[..nul]).map_err(|_| format!("non-UTF8 symbol name at {off:#x}"))
}

fn rel32_bytes(instr_end_va: u64, target_va: u64, what: &str) -> Result<[u8; 4], String> {
    let diff = (target_va as i128) - (instr_end_va as i128);
    let disp = i32::try_from(diff)
        .map_err(|_| format!("rel32 overflow for {what}: {instr_end_va:#x} -> {target_va:#x}"))?;
    Ok(disp.to_le_bytes())
}

#[derive(Clone, Copy)]
struct SecHdr {
    sh_name: usize,
    sh_addr: u64,
    sh_offset: usize,
    sh_size: usize,
    sh_link: usize,
    sh_entsize: usize,
}

/// Parse ELF64 x86-64 `vbtd`, validate all `.text`, `.dynsym`, `.rela.plt`, `.plt`, and
/// instruction-level anchors, and return `(patched_bytes, PatchReport)`.
pub fn patch_bytes(stock: &[u8]) -> Result<(Vec<u8>, PatchReport), String> {
    if stock.len() < 64 || &stock[0..4] != b"\x7fELF" {
        return Err("not an ELF binary".into());
    }
    if stock[4] != 2 || stock[5] != 1 {
        return Err("expected 64-bit little-endian ELF".into());
    }
    if rd_u16(stock, 18)? != 62 {
        return Err("expected EM_X86_64 (62)".into());
    }
    let shoff = usize::try_from(rd_u64(stock, 40)?).map_err(|_| "e_shoff overflow")?;
    let shentsize = usize::from(rd_u16(stock, 58)?);
    let shnum = usize::from(rd_u16(stock, 60)?);
    let shstrndx = usize::from(rd_u16(stock, 62)?);
    if shentsize != 64 || shnum == 0 || shstrndx >= shnum {
        return Err(format!("invalid ELF64 section header table (entsize={shentsize}, num={shnum}, str={shstrndx})"));
    }

    let mut shdrs = Vec::with_capacity(shnum);
    for i in 0..shnum {
        let base = shoff.checked_add(i * 64).ok_or("shdr offset overflow")?;
        let sh_name = rd_u32(stock, base)? as usize;
        let sh_addr = rd_u64(stock, base + 16)?;
        let sh_offset = usize::try_from(rd_u64(stock, base + 24)?).map_err(|_| "sh_offset overflow")?;
        let sh_size = usize::try_from(rd_u64(stock, base + 32)?).map_err(|_| "sh_size overflow")?;
        let sh_link = rd_u32(stock, base + 40)? as usize;
        let sh_entsize = usize::try_from(rd_u64(stock, base + 56)?).map_err(|_| "sh_entsize overflow")?;
        if sh_offset.checked_add(sh_size).is_none_or(|end| end > stock.len()) {
            // SHT_NOBITS (.bss) can extend past EOF; non-NOBITS sections we touch are checked on slice access.
        }
        shdrs.push(SecHdr { sh_name, sh_addr, sh_offset, sh_size, sh_link, sh_entsize });
    }

    let shstr_hdr = shdrs[shstrndx];
    let shstr = stock
        .get(shstr_hdr.sh_offset..shstr_hdr.sh_offset.saturating_add(shstr_hdr.sh_size))
        .ok_or("section header string table out of bounds")?;

    let mut by_name: HashMap<&str, SecHdr> = HashMap::new();
    for &s in &shdrs {
        if let Ok(n) = cstr(shstr, s.sh_name) {
            by_name.insert(n, s);
        }
    }

    let text = *by_name.get(".text").ok_or("missing .text section")?;
    let dynsym = *by_name.get(".dynsym").ok_or("missing .dynsym section")?;
    let rela_plt = *by_name.get(".rela.plt").ok_or("missing .rela.plt section")?;
    let plt = *by_name.get(".plt").ok_or("missing .plt section")?;

    if dynsym.sh_entsize != 24 || dynsym.sh_link >= shdrs.len() {
        return Err("invalid .dynsym header".into());
    }
    if rela_plt.sh_entsize != 24 {
        return Err("invalid .rela.plt entsize".into());
    }

    let dynstr_hdr = shdrs[dynsym.sh_link];
    let dynstr = stock
        .get(dynstr_hdr.sh_offset..dynstr_hdr.sh_offset.saturating_add(dynstr_hdr.sh_size))
        .ok_or(".dynstr out of bounds")?;

    let va_to_off = |va: u64, len: usize, label: &str| -> Result<usize, String> {
        let text_end = text.sh_addr.checked_add(text.sh_size as u64).ok_or(".text VA overflow")?;
        let end_va = va.checked_add(len as u64).ok_or("VA overflow")?;
        if va < text.sh_addr || end_va > text_end {
            return Err(format!("{label} ({va:#x}..{end_va:#x}) outside .text ({:#x}..{text_end:#x})", text.sh_addr));
        }
        let off = text.sh_offset + usize::try_from(va - text.sh_addr).map_err(|_| "offset overflow")?;
        if off.checked_add(len).is_none_or(|e| e > stock.len()) {
            return Err(format!("{label} file offset {off:#x}+{len} out of bounds"));
        }
        Ok(off)
    };

    let mut defined: HashMap<&str, (u64, usize)> = HashMap::new();
    let mut undef_idx: HashMap<&str, u32> = HashMap::new();
    let nsyms = dynsym.sh_size / 24;
    for idx in 0..nsyms {
        let base = dynsym.sh_offset + idx * 24;
        let st_name = rd_u32(stock, base)? as usize;
        let st_shndx = rd_u16(stock, base + 6)?;
        let st_value = rd_u64(stock, base + 8)?;
        let st_size = usize::try_from(rd_u64(stock, base + 16)?).map_err(|_| "st_size overflow")?;
        let raw_name = cstr(dynstr, st_name)?;
        let sym_name = raw_name.split('@').next().unwrap_or(raw_name);
        if st_shndx != 0 && st_value != 0 {
            defined.insert(sym_name, (st_value, st_size));
        } else if st_shndx == 0 && matches!(sym_name, "pthread_create" | "usleep") {
            undef_idx.insert(sym_name, idx as u32);
        }
    }

    // Build GOT-slot -> PLT-stub VA map directly from `.plt` (`ff 25 <disp32>`: `jmp [rip + disp32]`).
    let mut got_to_plt: HashMap<u64, u64> = HashMap::new();
    let plt_bytes = stock
        .get(plt.sh_offset..plt.sh_offset.saturating_add(plt.sh_size))
        .ok_or(".plt out of bounds")?;
    let step = if plt.sh_entsize >= 8 { plt.sh_entsize } else { 16 };
    let mut off = 0usize;
    while off + 6 <= plt_bytes.len() {
        if plt_bytes[off] == 0xFF && plt_bytes[off + 1] == 0x25 {
            let disp = rd_i32(plt_bytes, off + 2)?;
            let stub_va = plt.sh_addr + (off as u64);
            let got_va = (stub_va as i128 + 6 + i128::from(disp)) as u64;
            got_to_plt.insert(got_va, stub_va);
        }
        off += step;
    }

    let mut plt_va_for: HashMap<&str, u64> = HashMap::new();
    let nrela = rela_plt.sh_size / 24;
    for i in 0..nrela {
        let base = rela_plt.sh_offset + i * 24;
        let r_offset = rd_u64(stock, base)?;
        let r_info = rd_u64(stock, base + 8)?;
        let r_sym = (r_info >> 32) as u32;
        let r_type = (r_info & 0xFFFF_FFFF) as u32;
        if r_type == 7 {
            // R_X86_64_JUMP_SLOT
            for (&name, &want_idx) in &undef_idx {
                if r_sym == want_idx {
                    if let Some(&stub_va) = got_to_plt.get(&r_offset) {
                        plt_va_for.insert(name, stub_va);
                    }
                }
            }
        }
    }

    let req_sym = |name: &str| -> Result<(u64, usize), String> {
        defined.get(name).copied().ok_or_else(|| format!("missing .dynsym symbol {name}"))
    };
    let req_plt = |name: &str| -> Result<u64, String> {
        plt_va_for.get(name).copied().ok_or_else(|| format!("missing PLT slot for {name}"))
    };

    let (rdcfm_va, rdcfm_sz) = req_sym("_ZN13VBTSppManager21VBTSppReceivedDataCfmEP16T_VBT_EVENT_BASE")?;
    let (hook_va, hook_sz) = req_sym("_Z18BrcmSpp_uipc_cbackP6BT_HDR")?;
    let (rx_va, rx_sz) = req_sym("_ZN7BrcmSpp16BrcmSppRxOpenEvtEP11tBSA_DG_MSG")?;
    let (uipc_open, _) = req_sym("UIPC_Open_Client")?;
    let (uipc_read, _) = req_sym("UIPC_Read_Client")?;
    let (uipc_ioctl, _) = req_sym("UIPC_Ioctl_Client")?;
    let (spp_send, _) = req_sym("_Z12BrcmSpp_sendjPhi")?;
    let (con_of_uipc, _) = req_sym("_Z25BrcmSpp_con_get_from_uipch")?;
    let pthread_create = req_plt("pthread_create")?;
    let usleep = req_plt("usleep")?;

    let needed_rdcfm = 1 + CAVE_TEMPLATE.len();
    if rdcfm_sz < needed_rdcfm {
        return Err(format!(
            "VBTSppReceivedDataCfm too small ({rdcfm_sz} bytes, need >= {needed_rdcfm})"
        ));
    }
    if hook_sz < 16 {
        return Err(format!("BrcmSpp_uipc_cback too small ({hook_sz} bytes)"));
    }
    if rx_sz < 32 {
        return Err(format!("BrcmSppRxOpenEvt too small ({rx_sz} bytes)"));
    }

    let rdcfm_off = va_to_off(rdcfm_va, needed_rdcfm, "VBTSppReceivedDataCfm")?;
    let hook_off = va_to_off(hook_va, 6, "BrcmSpp_uipc_cback")?;
    let rx_off = va_to_off(rx_va, rx_sz, "BrcmSppRxOpenEvt")?;

    if stock[rdcfm_off] != 0x41 {
        return Err(format!(
            "VBTSppReceivedDataCfm prologue mismatch at {rdcfm_va:#x}: got {:#04x}, expected 0x41",
            stock[rdcfm_off]
        ));
    }
    if stock[hook_off..hook_off + 6] != HOOK_PROLOGUE {
        return Err(format!(
            "BrcmSpp_uipc_cback prologue mismatch at {hook_va:#x}: got {:02x?}",
            &stock[hook_off..hook_off + 6]
        ));
    }

    // Locate the unique `lea rsi, [rip + BrcmSpp_uipc_cback]; call UIPC_Open_Client; test al, al`
    // (`48 8d 35 <disp32> e8 <disp32> 84 c0`) sequence inside `BrcmSpp::BrcmSppRxOpenEvt`.
    let mut open_hits: Vec<(u64, usize)> = Vec::new();
    for rel in 7..rx_sz.saturating_sub(7) {
        let pos_off = rx_off + rel;
        let pos_va = rx_va + (rel as u64);
        if stock[pos_off] == 0xE8 {
            let disp = i64::from(rd_i32(stock, pos_off + 1)?);
            let target = (pos_va as i64 + 5 + disp) as u64;
            if target == uipc_open {
                if &stock[pos_off - 7..pos_off - 4] != b"\x48\x8d\x35" {
                    return Err(format!(
                        "UIPC_Open_Client call at {pos_va:#x} lacks `lea rsi, [rip+...]` prefix"
                    ));
                }
                let lea_disp = i64::from(rd_i32(stock, pos_off - 4)?);
                let lea_target = (pos_va as i64 + lea_disp) as u64;
                if lea_target != hook_va {
                    return Err(format!(
                        "UIPC_Open_Client call at {pos_va:#x} passes callback {lea_target:#x}, expected {hook_va:#x}"
                    ));
                }
                if &stock[pos_off + 5..pos_off + 7] != b"\x84\xc0" {
                    return Err(format!(
                        "UIPC_Open_Client call at {pos_va:#x} not followed by `test al, al`"
                    ));
                }
                open_hits.push((pos_va, pos_off));
            }
        }
    }
    if open_hits.len() != 1 {
        return Err(format!(
            "expected exactly 1 UIPC_Open_Client call inside BrcmSppRxOpenEvt, found {}",
            open_hits.len()
        ));
    }
    let (open_call_va, open_call_off) = open_hits[0];

    let cave_va = rdcfm_va + 1;
    let kick_va = cave_va + OPEN_KICK_OFF;
    let resume_va = hook_va + 6;
    let mut cave = CAVE_TEMPLATE;
    for &(disp_off, which) in &CAVE_REL32_SLOTS {
        let target_va = match which {
            RelTarget::UipcOpen => uipc_open,
            RelTarget::UipcRead => uipc_read,
            RelTarget::UipcIoctl => uipc_ioctl,
            RelTarget::SppSend => spp_send,
            RelTarget::ConOfUipc => con_of_uipc,
            RelTarget::PthreadCreate => pthread_create,
            RelTarget::Usleep => usleep,
            RelTarget::Resume => resume_va,
        };
        let instr_end_va = cave_va + (disp_off as u64) + 4;
        let bytes = rel32_bytes(instr_end_va, target_va, "cave slot")?;
        cave[disp_off..disp_off + 4].copy_from_slice(&bytes);
    }

    let stock_sha256 = sha256_hex(stock);
    let mut out = stock.to_vec();
    out[rdcfm_off] = 0xC3;
    out[rdcfm_off + 1..rdcfm_off + 1 + cave.len()].copy_from_slice(&cave);

    let hook_jmp = rel32_bytes(hook_va + 5, cave_va, "hook jmp")?;
    out[hook_off] = 0xE9;
    out[hook_off + 1..hook_off + 5].copy_from_slice(&hook_jmp);
    out[hook_off + 5] = 0x90;

    let open_rel = rel32_bytes(open_call_va + 5, kick_va, "open_kick call")?;
    out[open_call_off] = 0xE8;
    out[open_call_off + 1..open_call_off + 5].copy_from_slice(&open_rel);

    let patched_sha256 = sha256_hex(&out);
    Ok((
        out,
        PatchReport {
            stock_sha256,
            patched_sha256,
            rdcfm_va,
            hook_va,
            open_call_va,
        },
    ))
}

/// CLI entrypoint for `iap2bt patch-vbtd [--allow-unknown] [--verify <stock> | <stock> <out>]`.
pub fn cli(args: &[String]) -> i32 {
    let mut allow_unknown = false;
    let mut verify = false;
    let mut pos: Vec<&str> = Vec::new();
    for a in args {
        match a.as_str() {
            "--allow-unknown" => allow_unknown = true,
            "--verify" => verify = true,
            other => pos.push(other),
        }
    }
    match (verify, pos.as_slice()) {
        (true, [stock_path]) => {
            let raw = match std::fs::read(stock_path) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("vbtd-patch FAIL: read {stock_path}: {e}");
                    return 1;
                }
            };
            match patch_bytes(&raw).and_then(|(_, rep)| {
                let label = verify_known_target(&rep, allow_unknown)?;
                Ok((rep, label))
            }) {
                Ok((rep, label)) => {
                    println!(
                        "vbtd-patch ok ({label}): stock={} patched={} rdcfm={:#x} hook={:#x} open_call={:#x}",
                        rep.stock_sha256, rep.patched_sha256, rep.rdcfm_va, rep.hook_va, rep.open_call_va
                    );
                    0
                }
                Err(e) => {
                    eprintln!("vbtd-patch FAIL: {e}");
                    1
                }
            }
        }
        (false, [stock_path, out_path]) => {
            let raw = match std::fs::read(stock_path) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("vbtd-patch FAIL: read {stock_path}: {e}");
                    return 1;
                }
            };
            let (patched, rep) = match patch_bytes(&raw).and_then(|(patched, rep)| {
                verify_known_target(&rep, allow_unknown)?;
                Ok((patched, rep))
            }) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("vbtd-patch FAIL: {e}");
                    return 1;
                }
            };
            let tmp_path = format!("{out_path}.tmp.{}", std::process::id());
            let write_res = (|| -> std::io::Result<()> {
                let mut f = std::fs::File::create(&tmp_path)?;
                f.write_all(&patched)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    f.set_permissions(std::fs::Permissions::from_mode(0o755))?;
                }
                f.sync_all()?;
                drop(f);
                std::fs::rename(&tmp_path, out_path)?;
                Ok(())
            })();
            if let Err(e) = write_res {
                let _ = std::fs::remove_file(&tmp_path);
                eprintln!("vbtd-patch FAIL: write {out_path}: {e}");
                return 1;
            }
            let _ = Path::new(out_path);
            println!("{}", rep.patched_sha256);
            0
        }
        _ => {
            eprintln!("usage: iap2bt patch-vbtd [--allow-unknown] [--verify <stock_elf> | <stock_elf> <out_elf>]");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid synthetic ELF64 x86-64 `vbtd` image with real `.shstrtab`, `.dynstr`,
    /// `.dynsym`, `.rela.plt`, `.plt`, and `.text` sections so `patch_bytes` can be tested end-to-end
    /// without storing proprietary binaries in the repository.
    fn synthetic_vbtd_elf(rdcfm_size: usize, bad_hook: bool, duplicate_open_call: bool) -> Vec<u8> {
        let mut buf = vec![0u8; 0x8000];
        // ELF64 header
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 2; // ELF64
        buf[5] = 1; // LSB
        buf[6] = 1; // EV_CURRENT
        buf[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
        buf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        let shoff = 0x7000usize;
        buf[40..48].copy_from_slice(&(shoff as u64).to_le_bytes());
        buf[52..54].copy_from_slice(&64u16.to_le_bytes());
        buf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
        buf[60..62].copy_from_slice(&7u16.to_le_bytes());  // e_shnum
        buf[62..64].copy_from_slice(&1u16.to_le_bytes());  // e_shstrndx

        // Section 1: .shstrtab at 0x0200
        let shstr_bytes = b"\0.shstrtab\0.dynstr\0.dynsym\0.rela.plt\0.plt\0.text\0";
        buf[0x0200..0x0200 + shstr_bytes.len()].copy_from_slice(shstr_bytes);
        let sh_name_off = |needle: &[u8]| -> u32 {
            shstr_bytes
                .windows(needle.len())
                .position(|w| w == needle)
                .unwrap() as u32
        };

        // Section 2: .dynstr at 0x0300
        let sym_names = [
            "",
            "pthread_create@GLIBC_2.2.5",
            "usleep@GLIBC_2.2.5",
            "_ZN13VBTSppManager21VBTSppReceivedDataCfmEP16T_VBT_EVENT_BASE",
            "_Z18BrcmSpp_uipc_cbackP6BT_HDR",
            "_ZN7BrcmSpp16BrcmSppRxOpenEvtEP11tBSA_DG_MSG",
            "UIPC_Open_Client",
            "UIPC_Read_Client",
            "UIPC_Ioctl_Client",
            "_Z12BrcmSpp_sendjPhi",
            "_Z25BrcmSpp_con_get_from_uipch",
        ];
        let mut dynstr = Vec::new();
        let mut name_offs = Vec::new();
        for n in sym_names {
            name_offs.push(dynstr.len() as u32);
            dynstr.extend_from_slice(n.as_bytes());
            dynstr.push(0);
        }
        buf[0x0300..0x0300 + dynstr.len()].copy_from_slice(&dynstr);

        // Layout inside .plt (0x1000..0x1040) and .text (0x2000..0x6000), VA == file offset:
        let got_pthread = 0x6800u64;
        let got_usleep = 0x6808u64;
        let plt_pthread = 0x1010u64;
        let plt_usleep = 0x1020u64;
        // PLT stubs: ff 25 <disp32 to GOT>
        buf[0x1010] = 0xFF;
        buf[0x1011] = 0x25;
        buf[0x1012..0x1016].copy_from_slice(&((got_pthread as i32) - (plt_pthread as i32 + 6)).to_le_bytes());
        buf[0x1020] = 0xFF;
        buf[0x1021] = 0x25;
        buf[0x1022..0x1026].copy_from_slice(&((got_usleep as i32) - (plt_usleep as i32 + 6)).to_le_bytes());

        // Section 4: .rela.plt at 0x0900 (2 entries, 24 bytes each)
        let write_rela = |b: &mut [u8], off: usize, r_offset: u64, sym_idx: u64| {
            b[off..off + 8].copy_from_slice(&r_offset.to_le_bytes());
            let r_info = (sym_idx << 32) | 7u64; // R_X86_64_JUMP_SLOT
            b[off + 8..off + 16].copy_from_slice(&r_info.to_le_bytes());
        };
        write_rela(&mut buf, 0x0900, got_pthread, 1);
        write_rela(&mut buf, 0x0918, got_usleep, 2);

        let rdcfm_va = 0x2100u64;
        let hook_va = 0x3000u64;
        let rx_va = 0x3200u64;
        let uipc_open_va = 0x4000u64;
        let uipc_read_va = 0x4100u64;
        let uipc_ioctl_va = 0x4200u64;
        let spp_send_va = 0x4300u64;
        let con_uipc_va = 0x4400u64;

        // Populate .text prologues & BrcmSppRxOpenEvt call sequence
        buf[rdcfm_va as usize] = 0x41; // push r13
        if bad_hook {
            buf[hook_va as usize..hook_va as usize + 6].copy_from_slice(&[0x55, 0x48, 0x89, 0xE5, 0x90, 0x90]);
        } else {
            buf[hook_va as usize..hook_va as usize + 6].copy_from_slice(&HOOK_PROLOGUE);
        }

        let write_open_seq = |b: &mut [u8], call_va: u64| {
            let lea_off = (call_va - 7) as usize;
            b[lea_off..lea_off + 3].copy_from_slice(b"\x48\x8d\x35");
            let lea_disp = (hook_va as i32) - (call_va as i32);
            b[lea_off + 3..lea_off + 7].copy_from_slice(&lea_disp.to_le_bytes());
            let call_off = call_va as usize;
            b[call_off] = 0xE8;
            let call_disp = (uipc_open_va as i32) - (call_va as i32 + 5);
            b[call_off + 1..call_off + 5].copy_from_slice(&call_disp.to_le_bytes());
            b[call_off + 5..call_off + 7].copy_from_slice(b"\x84\xc0");
        };
        write_open_seq(&mut buf, rx_va + 0x40);
        if duplicate_open_call {
            write_open_seq(&mut buf, rx_va + 0x80);
        }

        // Section 3: .dynsym at 0x0500 (11 entries * 24 bytes)
        let syms: [(u32, u16, u64, u64); 11] = [
            (name_offs[0], 0, 0, 0),
            (name_offs[1], 0, 0, 0), // UND pthread_create
            (name_offs[2], 0, 0, 0), // UND usleep
            (name_offs[3], 6, rdcfm_va, rdcfm_size as u64),
            (name_offs[4], 6, hook_va, 128),
            (name_offs[5], 6, rx_va, 512),
            (name_offs[6], 6, uipc_open_va, 64),
            (name_offs[7], 6, uipc_read_va, 64),
            (name_offs[8], 6, uipc_ioctl_va, 64),
            (name_offs[9], 6, spp_send_va, 64),
            (name_offs[10], 6, con_uipc_va, 64),
        ];
        for (i, (nm, shndx, val, sz)) in syms.into_iter().enumerate() {
            let off = 0x0500 + i * 24;
            buf[off..off + 4].copy_from_slice(&nm.to_le_bytes());
            buf[off + 4] = 0x12; // STB_GLOBAL | STT_FUNC
            buf[off + 6..off + 8].copy_from_slice(&shndx.to_le_bytes());
            buf[off + 8..off + 16].copy_from_slice(&val.to_le_bytes());
            buf[off + 16..off + 24].copy_from_slice(&sz.to_le_bytes());
        }

        // Section headers at 0x7000
        let write_shdr = |b: &mut [u8], idx: usize, name: u32, sh_type: u32, addr: u64, off: u64, sz: u64, link: u32, entsz: u64| {
            let base = shoff + idx * 64;
            b[base..base + 4].copy_from_slice(&name.to_le_bytes());
            b[base + 4..base + 8].copy_from_slice(&sh_type.to_le_bytes());
            b[base + 16..base + 24].copy_from_slice(&addr.to_le_bytes());
            b[base + 24..base + 32].copy_from_slice(&off.to_le_bytes());
            b[base + 32..base + 40].copy_from_slice(&sz.to_le_bytes());
            b[base + 40..base + 44].copy_from_slice(&link.to_le_bytes());
            b[base + 56..base + 64].copy_from_slice(&entsz.to_le_bytes());
        };
        write_shdr(&mut buf, 1, sh_name_off(b".shstrtab\0"), 3, 0, 0x0200, shstr_bytes.len() as u64, 0, 0);
        write_shdr(&mut buf, 2, sh_name_off(b".dynstr\0"), 3, 0x0300, 0x0300, dynstr.len() as u64, 0, 0);
        write_shdr(&mut buf, 3, sh_name_off(b".dynsym\0"), 11, 0x0500, 0x0500, (11 * 24) as u64, 2, 24);
        write_shdr(&mut buf, 4, sh_name_off(b".rela.plt\0"), 4, 0x0900, 0x0900, (2 * 24) as u64, 3, 24);
        write_shdr(&mut buf, 5, sh_name_off(b".plt\0"), 1, 0x1000, 0x1000, 0x40, 0, 16);
        write_shdr(&mut buf, 6, sh_name_off(b".text\0"), 1, 0x2000, 0x2000, 0x4000, 0, 0);
        buf
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn synthetic_vbtd_patches_cleanly_and_fails_closed_on_anchor_mismatches() {
        let good = synthetic_vbtd_elf(853, false, false);
        let (patched, rep) = patch_bytes(&good).expect("valid synthetic vbtd should patch");
        assert_eq!(rep.rdcfm_va, 0x2100);
        assert_eq!(rep.hook_va, 0x3000);
        assert_eq!(rep.open_call_va, 0x3240);
        assert_eq!(patched[0x2100], 0xC3); // ret at VBTSppReceivedDataCfm
        assert_eq!(patched[0x3000], 0xE9); // jmp cave at BrcmSpp_uipc_cback
        assert_eq!(patched[0x3005], 0x90); // nop
        assert_eq!(patched[0x3240], 0xE8); // call open_kick
        let kick_disp = rd_i32(&patched, 0x3241).unwrap();
        assert_eq!((0x3240i64 + 5 + i64::from(kick_disp)) as u64, 0x2101 + OPEN_KICK_OFF);

        // Already-patched binary must fail closed (prologues no longer stock)
        assert!(patch_bytes(&patched).is_err());

        // VBTSppReceivedDataCfm too small (< 818 bytes) must fail closed
        let small = synthetic_vbtd_elf(817, false, false);
        assert!(patch_bytes(&small).unwrap_err().contains("too small"));

        // Modified BrcmSpp_uipc_cback prologue must fail closed
        let bad_hook = synthetic_vbtd_elf(853, true, false);
        assert!(patch_bytes(&bad_hook).unwrap_err().contains("prologue mismatch"));

        // Ambiguous duplicate UIPC_Open_Client call in BrcmSppRxOpenEvt must fail closed
        let dup_call = synthetic_vbtd_elf(853, false, true);
        assert!(patch_bytes(&dup_call).unwrap_err().contains("expected exactly 1"));
    }

    #[test]
    fn known_target_verification_enforces_pinned_hashes_and_allow_unknown() {
        let mk = |stock: &str, patched: &str| PatchReport {
            stock_sha256: stock.into(),
            patched_sha256: patched.into(),
            rdcfm_va: 0,
            hook_va: 0,
            open_call_va: 0,
        };
        assert_eq!(
            verify_known_target(
                &mk(
                    "55e21d077082e97f56fb113a1d3b216c0f2e63aa02fc4cd754a6593bc6cec9e0",
                    "7be165556713dcd7529638a597fc735c0e28d00e1d689c388d4b8a397c8a91dc"
                ),
                false
            ),
            Ok("vbtd-51 260128")
        );
        assert!(
            verify_known_target(
                &mk(
                    "55e21d077082e97f56fb113a1d3b216c0f2e63aa02fc4cd754a6593bc6cec9e0",
                    "0000000000000000000000000000000000000000000000000000000000000000"
                ),
                false
            )
            .unwrap_err()
            .contains("mismatch")
        );
        assert_eq!(
            verify_known_target(
                &mk(
                    "8de06ef7039c7d48c824419df20448e328525ef50f3ecd34b3bd348cbd5ae75b",
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                ),
                false
            ),
            Ok("vbtd-63 260820")
        );
        let unk = mk("1111", "2222");
        assert!(verify_known_target(&unk, false).unwrap_err().contains("unrecognized"));
        assert_eq!(verify_known_target(&unk, true), Ok("unknown (allowed)"));
    }
}
