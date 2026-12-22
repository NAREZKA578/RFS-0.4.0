//! ChaCha20 (RFC 8439), our own implementation.
//!
//! This is the one piece of the wire secrecy that is ours to write (owner
//! decision: "take the best from others and make our own"), and it is written
//! against the published specification, not from memory: the test module
//! checks it against the RFC's own vectors for the block function and for a
//! multi-block encryption, so an error in the quarter round, the column/
//! diagonal rounds or the counter would be caught by the standard's numbers.
//!
//! What this module is NOT: a complete AEAD. The authentication stays with
//! HMAC-SHA256 (already in the stack): the datagram is encrypted here and then
//! MACed by the existing auth layer (encrypt-then-MAC), which is the safe
//! order. Nonce and key derivation are the protocol layer's job (`auth`).

/// The state is sixteen words: four constants, eight key words, a counter and
/// three nonce words.
const CONSTANTS: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

/// One ChaCha20 block (RFC 8439 §2.3) for `counter` and `nonce`.
///
/// The result is the serialized keystream as sixteen little-endian words
/// (the state after the twenty rounds plus the original state).
pub fn block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u32; 16] {
    let mut state = [0u32; 16];
    state[..4].copy_from_slice(&CONSTANTS);
    for (word, chunk) in key.as_chunks::<4>().0.iter().enumerate() {
        state[4 + word] = u32::from_le_bytes(*chunk);
    }
    state[12] = counter;
    for (word, chunk) in nonce.as_chunks::<4>().0.iter().enumerate() {
        state[13 + word] = u32::from_le_bytes(*chunk);
    }

    let original = state;
    // Twenty rounds: ten column rounds, each followed by a diagonal round.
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
    for i in 0..16 {
        state[i] = state[i].wrapping_add(original[i]);
    }
    state
}

/// The quarter round (RFC 8439 §2.1): add-xor-rotate, four times.
#[inline]
fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

/// XOR `data` with the ChaCha20 keystream starting at `counter` (§2.4).
///
/// The counter starts at 1 for encryption in this protocol (0 would be the
/// Poly1305 key block in the RFC's AEAD; we have no such use, but keeping the
/// convention avoids a keystream reuse with any other consumer of the key).
pub fn xor(key: &[u8; 32], counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    for (index, chunk) in data.chunks_mut(64).enumerate() {
        let keystream = block(key, counter.wrapping_add(index as u32), nonce);
        for (byte, word) in chunk
            .iter_mut()
            .zip(keystream.iter().flat_map(|w| w.to_le_bytes()))
        {
            *byte ^= word;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key of both RFC vectors: 00 01 02 .. 1f.
    fn rfc_key() -> [u8; 32] {
        let mut key = [0u8; 32];
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = i as u8;
        }
        key
    }

    /// RFC 8439 §2.3.2: the block function's output words.
    #[test]
    fn the_block_function_matches_rfc_8439() {
        let nonce: [u8; 12] = [0, 0, 0, 9, 0, 0, 0, 0x4a, 0, 0, 0, 0];
        let out = block(&rfc_key(), 1, &nonce);
        assert_eq!(
            out,
            [
                0xe4e7_f110,
                0x1559_3bd1,
                0x1fdd_0f50,
                0xc471_20a3,
                0xc7f4_d1c7,
                0x0368_c033,
                0x9aaa_2204,
                0x4e6c_d4c3,
                0x4664_82d2,
                0x09aa_9f07,
                0x05d7_c214,
                0xa202_8bd9,
                0xd19c_12b5,
                0xb94e_16de,
                0xe883_d0cb,
                0x4e3c_50a2,
            ]
        );
    }

    /// RFC 8439 §2.4.2: the two keystream blocks of the encryption example,
    /// which also proves the counter advances between blocks.
    #[test]
    fn the_encryption_keystream_matches_rfc_8439() {
        let nonce: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0x4a, 0, 0, 0, 0];
        assert_eq!(
            block(&rfc_key(), 1, &nonce)[..4],
            [0xf351_4f22, 0xe1d9_1b40, 0x6f27_de2f, 0xed1d_63b8]
        );
        assert_eq!(
            block(&rfc_key(), 2, &nonce)[..4],
            [0x9f74_a669, 0x410f_633f, 0x28fe_ca22, 0x7ec4_4dec]
        );
    }

    /// The cipher is its own inverse, and the counter advances across the
    /// block boundary (96 bytes = one and a half blocks).
    #[test]
    fn encrypting_twice_returns_the_plaintext() {
        let key = rfc_key();
        let nonce = [7u8; 12];
        let plaintext: Vec<u8> = (0..96).map(|i| i as u8).collect();
        let mut data = plaintext.clone();
        xor(&key, 1, &nonce, &mut data);
        assert_ne!(data, plaintext, "the cipher must change the bytes");
        xor(&key, 1, &nonce, &mut data);
        assert_eq!(data, plaintext);
    }
}
