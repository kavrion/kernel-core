//! Kernel CSPRNG: ChaCha20 DRBG seeded from hardware and boot entropy.
//!
//! The generator exposes a small reusable API for the kernel and service
//! crates. Hardware entropy comes from `RDRAND`/`RDSEED` when CPUID advertises
//! them; callers can also mix virtio-rng, TPM or boot metadata with
//! [`add_entropy`]. Until enough credit has been accumulated [`fill_bytes`]
//! reports failure and only [`fill_bytes_insecure`] produces output, matching
//! the `getrandom` `GRND_INSECURE` distinction.
//!
//! The DRBG state is a ChaCha20 key/nonce/counter triple. Each entropy input
//! is absorbed by running a ChaCha20 block and XORing the input into the next
//! 256-bit key, then resetting the block counter. Output blocks advance the
//! 32-bit counter and the key is re-derived after [`REKEY_BLOCKS`] blocks.

use crate::sync::SpinLock;

/// Entropy credit needed before blocking random requests are satisfied.
pub const READY_BITS: u32 = 256;
/// Upper bound for accumulated entropy credit.
const MAX_CREDIT_BITS: u32 = 4096;
/// Number of output blocks generated before re-deriving the stream key.
const REKEY_BLOCKS: u32 = 1 << 16;

const CHACHA_CONSTANTS: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

struct Drbg {
    key: [u32; 8],
    nonce: [u32; 3],
    counter: u32,
    blocks: u32,
    credit_bits: u32,
    ready: bool,
}

impl Drbg {
    const fn new() -> Self {
        Self {
            key: [
                0x9e37_79b9,
                0x7f4a_7c15,
                0xf39c_c060,
                0x5f4b_c6a7,
                0x84ca_a8ec,
                0x4a5e_6f2d,
                0x2a6c_1b3f,
                0x7c4d_8e91,
            ],
            nonce: [0x517c_c1b7, 0x2722_0a95, 0x3d5d_8f4c],
            counter: 0,
            blocks: 0,
            credit_bits: 0,
            ready: false,
        }
    }

    fn next_block(&mut self, out: &mut [u8; 64]) {
        chacha20_block(&self.key, self.counter, &self.nonce, out);
        self.counter = self.counter.wrapping_add(1);
        if self.counter == 0 {
            // Carry into the nonce so the keystream never repeats after 2^32
            // blocks.
            self.nonce[0] = self.nonce[0].wrapping_add(1);
            if self.nonce[0] == 0 {
                self.nonce[1] = self.nonce[1].wrapping_add(1);
                if self.nonce[1] == 0 {
                    self.nonce[2] = self.nonce[2].wrapping_add(1);
                }
            }
        }
    }

    fn absorb(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        for chunk in bytes.chunks(64) {
            let mut block = [0u8; 64];
            block[..chunk.len()].copy_from_slice(chunk);
            let mut output = [0u8; 64];
            self.next_block(&mut output);
            let mut next_key = [0u32; 8];
            for (index, word) in next_key.iter_mut().enumerate() {
                let offset = index * 4;
                let mix = u32::from_le_bytes([
                    block[offset] ^ output[offset],
                    block[offset + 1] ^ output[offset + 1],
                    block[offset + 2] ^ output[offset + 2],
                    block[offset + 3] ^ output[offset + 3],
                ]);
                *word = mix;
            }
            if next_key.iter().all(|word| *word == 0) {
                next_key[0] = 0x6a09_e667;
                next_key[4] = 0xbb67_ae85;
            }
            self.key = next_key;
            self.nonce = [
                u32::from_le_bytes([output[32], output[33], output[34], output[35]]),
                u32::from_le_bytes([output[36], output[37], output[38], output[39]]),
                u32::from_le_bytes([output[40], output[41], output[42], output[43]]),
            ];
            self.counter = 0;
            self.blocks = 0;
        }
    }

    fn rekey_stream(&mut self) {
        let mut output = [0u8; 64];
        self.next_block(&mut output);
        let mut key = [0u32; 8];
        for (index, word) in key.iter_mut().enumerate() {
            let offset = index * 4;
            *word = u32::from_le_bytes([
                output[offset],
                output[offset + 1],
                output[offset + 2],
                output[offset + 3],
            ]);
        }
        self.key = key;
        self.nonce = [
            u32::from_le_bytes([output[32], output[33], output[34], output[35]]),
            u32::from_le_bytes([output[36], output[37], output[38], output[39]]),
            u32::from_le_bytes([output[40], output[41], output[42], output[43]]),
        ];
        self.counter = 0;
        self.blocks = 0;
    }

    fn add(&mut self, bytes: &[u8], credit_bits: u32) {
        if !bytes.is_empty() {
            self.absorb(bytes);
        }
        self.credit_bits = self
            .credit_bits
            .saturating_add(credit_bits)
            .min(MAX_CREDIT_BITS);
        if self.credit_bits >= READY_BITS {
            self.ready = true;
        }
    }

    fn fill(&mut self, buffer: &mut [u8], allow_unready: bool) -> bool {
        if !self.ready && !allow_unready {
            return false;
        }
        for chunk in buffer.chunks_mut(64) {
            if self.blocks >= REKEY_BLOCKS {
                self.rekey_stream();
            }
            let mut block = [0u8; 64];
            self.next_block(&mut block);
            self.blocks = self.blocks.saturating_add(1);
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        true
    }
}

static DRBG: SpinLock<Drbg> = SpinLock::new(Drbg::new());

fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] ^= state[a];
    state[d] = state[d].rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] ^= state[c];
    state[b] = state[b].rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] ^= state[a];
    state[d] = state[d].rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] ^= state[c];
    state[b] = state[b].rotate_left(7);
}

/// One ChaCha20 block with a 256-bit key, 32-bit counter and 96-bit nonce.
pub(crate) fn chacha20_block(key: &[u32; 8], counter: u32, nonce: &[u32; 3], out: &mut [u8; 64]) {
    let mut initial = [0u32; 16];
    initial[0..4].copy_from_slice(&CHACHA_CONSTANTS);
    initial[4..12].copy_from_slice(key);
    initial[12] = counter;
    initial[13..16].copy_from_slice(nonce);
    let mut state = initial;
    for _ in 0..10 {
        quarter_round(&mut state, 0, 4, 8, 12);
        quarter_round(&mut state, 1, 5, 9, 13);
        quarter_round(&mut state, 2, 6, 10, 14);
        quarter_round(&mut state, 3, 7, 11, 15);
        quarter_round(&mut state, 0, 5, 10, 15);
        quarter_round(&mut state, 1, 6, 11, 12);
        quarter_round(&mut state, 2, 7, 8, 13);
        quarter_round(&mut state, 3, 4, 9, 14);
    }
    for (index, word) in state.iter_mut().enumerate() {
        *word = word.wrapping_add(initial[index]);
        let bytes = word.to_le_bytes();
        let offset = index * 4;
        out[offset..offset + 4].copy_from_slice(&bytes);
    }
}

/// Mix additional entropy bytes into the global DRBG.
///
/// `credit_bits` is the conservative entropy estimate for `bytes`; hardware
/// or device inputs should pass 256 for a 32-byte seed, boot metadata passes 0
/// unless it came from a trusted random source.
pub fn add_entropy(bytes: &[u8], credit_bits: u32) {
    DRBG.lock().add(bytes, credit_bits);
}

/// Return whether the DRBG has accumulated enough entropy credit for normal
/// blocking requests.
pub fn is_ready() -> bool {
    DRBG.lock().ready
}

/// Current entropy credit in bits.
pub fn entropy_bits() -> u32 {
    DRBG.lock().credit_bits
}

/// Fill `buffer` from the CSPRNG, failing when not yet ready.
pub fn fill_bytes(buffer: &mut [u8]) -> bool {
    DRBG.lock().fill(buffer, false)
}

/// Fill `buffer` even when the generator has not reached full credit.
///
/// This is the `GRND_INSECURE` path: output still comes from the ChaCha20
/// DRBG seeded with whatever boot/hardware entropy was mixed in, but callers
/// must not treat it as fully unpredictable.
pub fn fill_bytes_insecure(buffer: &mut [u8]) {
    let _ = DRBG.lock().fill(buffer, true);
}

#[cfg(all(target_arch = "x86_64", not(test)))]
fn rdrand64() -> Option<u64> {
    let mut value = 0u64;
    for _ in 0..10 {
        let ok: u8;
        // SAFETY: RDRAND is only executed after CPUID advertised it. The
        // operand is a register and the instruction has no memory side
        // effects.
        unsafe {
            core::arch::asm!(
                "rdrand {value}",
                "setc {ok}",
                value = out(reg) value,
                ok = out(reg_byte) ok,
                options(nomem, nostack, preserves_flags)
            );
        }
        if ok != 0 {
            return Some(value);
        }
        core::hint::spin_loop();
    }
    None
}

#[cfg(all(target_arch = "x86_64", not(test)))]
fn rdseed64() -> Option<u64> {
    let mut value = 0u64;
    for _ in 0..10 {
        let ok: u8;
        // SAFETY: RDSEED is only executed after CPUID advertised it. The
        // operand is a register and the instruction has no memory side
        // effects.
        unsafe {
            core::arch::asm!(
                "rdseed {value}",
                "setc {ok}",
                value = out(reg) value,
                ok = out(reg_byte) ok,
                options(nomem, nostack, preserves_flags)
            );
        }
        if ok != 0 {
            return Some(value);
        }
        core::hint::spin_loop();
    }
    None
}

#[cfg(not(all(target_arch = "x86_64", not(test))))]
fn rdrand64() -> Option<u64> {
    None
}

#[cfg(not(all(target_arch = "x86_64", not(test))))]
fn rdseed64() -> Option<u64> {
    None
}

/// Try to mix fresh hardware entropy from RDRAND/RDSEED into the DRBG.
///
/// Returns `true` when at least one hardware word was collected. Timing
/// samples are always mixed as a zero-credit fallback so the key changes on
/// every call even on CPUs without a hardware RNG.
pub fn seed_from_hardware() -> bool {
    let features = crate::arch::x86_64::cpuid::detect();
    let mut hardware = [0u8; 32];
    let mut collected = 0usize;
    if features.rdseed {
        while collected + 8 <= hardware.len() {
            match rdseed64() {
                Some(word) => {
                    hardware[collected..collected + 8].copy_from_slice(&word.to_le_bytes());
                    collected += 8;
                }
                None => break,
            }
        }
    }
    if collected < hardware.len() && features.rdrand {
        while collected + 8 <= hardware.len() {
            match rdrand64() {
                Some(word) => {
                    hardware[collected..collected + 8].copy_from_slice(&word.to_le_bytes());
                    collected += 8;
                }
                None => break,
            }
        }
    }
    let mut timing = [0u8; 32];
    for chunk in timing.chunks_mut(8) {
        let sample = crate::cpu::rdtsc();
        chunk.copy_from_slice(&sample.to_le_bytes());
    }
    let state = &mut *DRBG.lock();
    if collected > 0 {
        let credit = u32::try_from(collected)
            .unwrap_or(READY_BITS)
            .saturating_mul(8);
        state.add(&hardware[..collected], credit);
    }
    state.add(&timing, 0);
    collected > 0
}

/// Seed the global DRBG during early boot.
pub fn init_early() {
    let _ = seed_from_hardware();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chacha20_block_matches_rfc7539_vector() {
        let mut key = [0u32; 8];
        for (index, word) in key.iter_mut().enumerate() {
            let base = (index * 4) as u8;
            *word = u32::from_le_bytes([base, base + 1, base + 2, base + 3]);
        }
        let nonce = [0x0900_0000u32, 0x4a00_0000u32, 0x0000_0000u32];
        let mut out = [0u8; 64];
        chacha20_block(&key, 1, &nonce, &mut out);
        let expected: [u8; 64] = [
            0x10, 0xf1, 0xe7, 0xe4, 0xd1, 0x3b, 0x59, 0x15, 0x50, 0x0f, 0xdd, 0x1f, 0xa3, 0x20,
            0x71, 0xc4, 0xc7, 0xd1, 0xf4, 0xc7, 0x33, 0xc0, 0x68, 0x03, 0x04, 0x22, 0xaa, 0x9a,
            0xc3, 0xd4, 0x6c, 0x4e, 0xd2, 0x82, 0x64, 0x46, 0x07, 0x9f, 0xaa, 0x09, 0x14, 0xc2,
            0xd7, 0x05, 0xd9, 0x8b, 0x02, 0xa2, 0xb5, 0x12, 0x9c, 0xd1, 0xde, 0x16, 0x4e, 0xb9,
            0xcb, 0xd0, 0x83, 0xe8, 0xa2, 0x50, 0x3c, 0x4e,
        ];
        assert_eq!(out, expected);
    }

    #[test]
    fn drbg_requires_credit_then_streams_distinct_bytes() {
        let mut drbg = Drbg::new();
        let mut buffer = [0u8; 16];
        assert!(!drbg.fill(&mut buffer, false));
        drbg.fill(&mut buffer, true);
        assert!(buffer.iter().any(|byte| *byte != 0));

        let mut seed = [0u8; 32];
        for (index, byte) in seed.iter_mut().enumerate() {
            *byte = index as u8;
        }
        drbg.add(&seed, READY_BITS);
        assert!(drbg.ready);
        assert_eq!(drbg.credit_bits, READY_BITS);

        let mut first = [0u8; 32];
        let mut second = [0u8; 32];
        assert!(drbg.fill(&mut first, false));
        assert!(drbg.fill(&mut second, false));
        assert_ne!(first, second);
        assert_ne!(drbg.key, Drbg::new().key);
    }

    #[test]
    fn adding_entropy_changes_the_next_output() {
        let mut a = Drbg::new();
        a.add(b"seed-a", READY_BITS);
        let mut first = [0u8; 32];
        a.fill(&mut first, false);

        let mut b = Drbg::new();
        b.add(b"seed-b", READY_BITS);
        let mut second = [0u8; 32];
        b.fill(&mut second, false);
        assert_ne!(first, second);

        a.add(b"more", 0);
        let mut third = [0u8; 32];
        a.fill(&mut third, false);
        assert_ne!(first, third);
    }

    #[test]
    fn rekey_never_repeats_the_stream() {
        let mut drbg = Drbg::new();
        drbg.add(b"rekey-seed", READY_BITS);
        let mut blocks = [[0u8; 64]; 2];
        assert!(drbg.fill(&mut blocks[0], false));
        drbg.blocks = REKEY_BLOCKS;
        assert!(drbg.fill(&mut blocks[1], false));
        assert_ne!(blocks[0], blocks[1]);
        assert_eq!(drbg.blocks, 1);
    }
}
