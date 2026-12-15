//! Pure-`std` Spotify Connect Zeroconf receiver:
//! - RFC 6762 mDNS packet builder, bounded parser, query responder, and `SO_REUSEADDR`/`SO_REUSEPORT` multicast broadcaster
//! - RFC 2409 Oakley Group 1 (768-bit MODP) Diffie-Hellman key exchange with peer range validation
//! - Spotifast-compatible outer AES-128-CTR + HMAC-SHA1 and inner PBKDF2-HMAC-SHA1 + AES-192-ECB + XOR + varint credential decryption
//! - Pure-`std` HTTP `/zc` server (`getInfo`, `addUser`, `resetUsers`) with Slowloris deadline, 16 KB body cap, and lock-free callbacks

use spotirust_core::crypto::{aes128_ctr, base64_decode, base64_encode, ct_eq, hmac_sha1, random_bytes, sha1, sha1_hex};
use spotirust_core::error::{Error, Result};
use spotirust_core::json::JsonValue;
use std::fmt;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SERVICE_TYPE: &str = "_spotify-connect._tcp.local.";
pub const MDNS_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
pub const DEVICE_TYPE: &str = "TV";

const MAX_HTTP_BODY_BYTES: usize = 16 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const HTTP_REQUEST_DEADLINE: Duration = Duration::from_secs(5);
const MAX_EVENT_QUEUE: usize = 64;
const MAX_MDNS_RECORDS: usize = 64;
const MAX_CONCURRENT_ZC_WORKERS: usize = 4;

/// Spotify's Zeroconf login fixed initialisation vector (matching Spotifast).
pub const FIXED_IV: [u8; 16] = [
    253, 81, 222, 19, 70, 203, 45, 89, 141, 68, 210, 240, 93, 20, 76, 30,
];

/// Oakley Group 1 (768-bit MODP) prime used by Spotify Connect Zeroconf DH.
const DH_PRIME_BE: [u8; 96] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xC9, 0x0F, 0xDA, 0xA2, 0x21, 0x68, 0xC2, 0x34,
    0xC4, 0xC6, 0x62, 0x8B, 0x80, 0xDC, 0x1C, 0xD1, 0x29, 0x02, 0x4E, 0x08, 0x8A, 0x67, 0xCC, 0x74,
    0x02, 0x0B, 0xBE, 0xA6, 0x3B, 0x13, 0x9B, 0x22, 0x51, 0x4A, 0x08, 0x79, 0x8E, 0x34, 0x04, 0xDD,
    0xEF, 0x95, 0x19, 0xB3, 0xCD, 0x3A, 0x43, 0x1B, 0x30, 0x2B, 0x0A, 0x6D, 0xF2, 0x5F, 0x14, 0x37,
    0x4F, 0xE1, 0x35, 0x6D, 0x6D, 0x51, 0xC2, 0x45, 0xE4, 0x85, 0xB5, 0x76, 0x62, 0x5E, 0x7E, 0xC6,
    0xF4, 0x4C, 0x42, 0xE9, 0xA6, 0x3A, 0x36, 0x20, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];

// ============================================================================
// Pure-std PBKDF2-HMAC-SHA1 & AES-192-ECB (FIPS 197)
// ============================================================================

/// RFC 2898 PBKDF2 with HMAC-SHA1.
pub fn pbkdf2_hmac_sha1(password: &[u8], salt: &[u8], iterations: u32, out_len: usize) -> Vec<u8> {
    if out_len == 0 || iterations == 0 {
        return vec![0u8; out_len];
    }
    let mut out = Vec::with_capacity(out_len);
    let mut block_index: u32 = 1;
    while out.len() < out_len {
        let mut salt_block = Vec::with_capacity(salt.len() + 4);
        salt_block.extend_from_slice(salt);
        salt_block.extend_from_slice(&block_index.to_be_bytes());

        let mut u = hmac_sha1(password, &salt_block);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha1(password, &u);
            for (dst, &src) in t.iter_mut().zip(u.iter()) {
                *dst ^= src;
            }
        }
        let take = (out_len - out.len()).min(20);
        out.extend_from_slice(&t[..take]);
        block_index = block_index.wrapping_add(1);
    }
    out
}

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const AES_INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

const AES_RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1b)
}

#[inline]
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

/// FIPS 197 AES-192 key expansion (Nk = 6, Nr = 12 -> 13 round keys of 16 bytes).
fn aes192_expand_key(key: &[u8; 24]) -> [[u8; 16]; 13] {
    let mut w = [[0u8; 4]; 52];
    for i in 0..6 {
        w[i] = [key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]];
    }
    for i in 6..52 {
        let mut temp = w[i - 1];
        if i % 6 == 0 {
            temp = [
                AES_SBOX[temp[1] as usize] ^ AES_RCON[(i / 6) - 1],
                AES_SBOX[temp[2] as usize],
                AES_SBOX[temp[3] as usize],
                AES_SBOX[temp[0] as usize],
            ];
        }
        w[i] = [
            w[i - 6][0] ^ temp[0],
            w[i - 6][1] ^ temp[1],
            w[i - 6][2] ^ temp[2],
            w[i - 6][3] ^ temp[3],
        ];
    }
    let mut round_keys = [[0u8; 16]; 13];
    for r in 0..13 {
        for c in 0..4 {
            round_keys[r][4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
        }
    }
    round_keys
}

fn aes192_encrypt_block(round_keys: &[[u8; 16]; 13], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= round_keys[0][i];
    }
    for r in 1..12 {
        for b in &mut s {
            *b = AES_SBOX[*b as usize];
        }
        // ShiftRows
        let t = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t;
        s.swap(2, 10);
        s.swap(6, 14);
        let t = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t;
        // MixColumns
        for c in 0..4 {
            let i = c * 4;
            let (s0, s1, s2, s3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
            let tmp = s0 ^ s1 ^ s2 ^ s3;
            s[i] ^= tmp ^ xtime(s0 ^ s1);
            s[i + 1] ^= tmp ^ xtime(s1 ^ s2);
            s[i + 2] ^= tmp ^ xtime(s2 ^ s3);
            s[i + 3] ^= tmp ^ xtime(s3 ^ s0);
        }
        for i in 0..16 {
            s[i] ^= round_keys[r][i];
        }
    }
    for b in &mut s {
        *b = AES_SBOX[*b as usize];
    }
    let t = s[1];
    s[1] = s[5];
    s[5] = s[9];
    s[9] = s[13];
    s[13] = t;
    s.swap(2, 10);
    s.swap(6, 14);
    let t = s[15];
    s[15] = s[11];
    s[11] = s[7];
    s[7] = s[3];
    s[3] = t;
    for i in 0..16 {
        s[i] ^= round_keys[12][i];
    }
    s
}

fn aes192_decrypt_block(round_keys: &[[u8; 16]; 13], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= round_keys[12][i];
    }
    for r in (1..12).rev() {
        // InvShiftRows
        let t = s[13];
        s[13] = s[9];
        s[9] = s[5];
        s[5] = s[1];
        s[1] = t;
        s.swap(2, 10);
        s.swap(6, 14);
        let t = s[3];
        s[3] = s[7];
        s[7] = s[11];
        s[11] = s[15];
        s[15] = t;
        // InvSubBytes
        for b in &mut s {
            *b = AES_INV_SBOX[*b as usize];
        }
        // AddRoundKey
        for i in 0..16 {
            s[i] ^= round_keys[r][i];
        }
        // InvMixColumns
        for c in 0..4 {
            let i = c * 4;
            let (s0, s1, s2, s3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
            s[i] = gf_mul(s0, 0x0e) ^ gf_mul(s1, 0x0b) ^ gf_mul(s2, 0x0d) ^ gf_mul(s3, 0x09);
            s[i + 1] = gf_mul(s0, 0x09) ^ gf_mul(s1, 0x0e) ^ gf_mul(s2, 0x0b) ^ gf_mul(s3, 0x0d);
            s[i + 2] = gf_mul(s0, 0x0d) ^ gf_mul(s1, 0x09) ^ gf_mul(s2, 0x0e) ^ gf_mul(s3, 0x0b);
            s[i + 3] = gf_mul(s0, 0x0b) ^ gf_mul(s1, 0x0d) ^ gf_mul(s2, 0x09) ^ gf_mul(s3, 0x0e);
        }
    }
    // Final round (no InvMixColumns)
    let t = s[13];
    s[13] = s[9];
    s[9] = s[5];
    s[5] = s[1];
    s[1] = t;
    s.swap(2, 10);
    s.swap(6, 14);
    let t = s[3];
    s[3] = s[7];
    s[7] = s[11];
    s[11] = s[15];
    s[15] = t;
    for b in &mut s {
        *b = AES_INV_SBOX[*b as usize];
    }
    for i in 0..16 {
        s[i] ^= round_keys[0][i];
    }
    s
}

pub fn aes192_ecb_encrypt(key: &[u8; 24], data: &[u8]) -> Result<Vec<u8>> {
    if data.len() % 16 != 0 {
        return Err(Error::Decode("AES-192-ECB input must be a multiple of 16 bytes".into()));
    }
    let rk = aes192_expand_key(key);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        block.copy_from_slice(chunk);
        out.extend_from_slice(&aes192_encrypt_block(&rk, &block));
    }
    Ok(out)
}

pub fn aes192_ecb_decrypt(key: &[u8; 24], data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() || data.len() % 16 != 0 {
        return Err(Error::Decode("AES-192-ECB ciphertext must be a non-empty multiple of 16 bytes".into()));
    }
    let rk = aes192_expand_key(key);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        block.copy_from_slice(chunk);
        out.extend_from_slice(&aes192_decrypt_block(&rk, &block));
    }
    Ok(out)
}

// ============================================================================
// Pure-std BigUint for 768-bit Diffie-Hellman modular exponentiation
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
struct BigUint {
    limbs: Vec<u32>,
}

impl BigUint {
    fn zero() -> Self {
        Self { limbs: Vec::new() }
    }

    fn one() -> Self {
        Self { limbs: vec![1] }
    }

    fn from_u32(v: u32) -> Self {
        if v == 0 {
            Self::zero()
        } else {
            Self { limbs: vec![v] }
        }
    }

    fn trim(&mut self) {
        while let Some(&0) = self.limbs.last() {
            self.limbs.pop();
        }
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::with_capacity((bytes.len() + 3) / 4);
        let mut i = bytes.len();
        while i > 0 {
            let start = i.saturating_sub(4);
            let mut word = 0u32;
            for &b in &bytes[start..i] {
                word = (word << 8) | (b as u32);
            }
            limbs.push(word);
            i = start;
        }
        let mut res = Self { limbs };
        res.trim();
        res
    }

    fn to_be_bytes_padded(&self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut pos = len;
        for &limb in &self.limbs {
            let bytes = limb.to_be_bytes();
            for &b in bytes.iter().rev() {
                if pos == 0 {
                    return out;
                }
                pos -= 1;
                out[pos] = b;
            }
        }
        out
    }

    /// Big-endian bytes without leading zeros (matches `num_bigint::BigUint::to_bytes_be`).
    fn to_be_bytes(&self) -> Vec<u8> {
        if self.limbs.is_empty() {
            return vec![0];
        }
        let mut out = Vec::with_capacity(self.limbs.len() * 4);
        for &limb in self.limbs.iter().rev() {
            out.extend_from_slice(&limb.to_be_bytes());
        }
        let first_nz = out.iter().position(|&b| b != 0).unwrap_or(out.len() - 1);
        out.split_off(first_nz)
    }

    fn cmp_val(&self, other: &Self) -> std::cmp::Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for (&a, &b) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
            if a != b {
                return a.cmp(&b);
            }
        }
        std::cmp::Ordering::Equal
    }

    fn bit_len(&self) -> usize {
        if let Some(&top) = self.limbs.last() {
            (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
        } else {
            0
        }
    }

    fn get_bit(&self, idx: usize) -> bool {
        let limb = idx / 32;
        let bit = idx % 32;
        if limb < self.limbs.len() {
            ((self.limbs[limb] >> bit) & 1) != 0
        } else {
            false
        }
    }

    fn shl1(&mut self) {
        let mut carry = 0u32;
        for limb in &mut self.limbs {
            let next_carry = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next_carry;
        }
        if carry != 0 {
            self.limbs.push(carry);
        }
    }

    fn sub_assign(&mut self, other: &Self) {
        let mut borrow = 0u64;
        for i in 0..self.limbs.len() {
            let a = self.limbs[i] as u64;
            let b = if i < other.limbs.len() {
                other.limbs[i] as u64
            } else {
                0
            };
            let sub = b + borrow;
            if a >= sub {
                self.limbs[i] = (a - sub) as u32;
                borrow = 0;
            } else {
                self.limbs[i] = ((1u64 << 32) + a - sub) as u32;
                borrow = 1;
            }
        }
        self.trim();
    }

    fn mul(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let mut out = vec![0u32; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in other.limbs.iter().enumerate() {
                let prod = (a as u64) * (b as u64) + (out[i + j] as u64) + carry;
                out[i + j] = (prod & 0xFFFF_FFFF) as u32;
                carry = prod >> 32;
            }
            if carry != 0 {
                out[i + other.limbs.len()] = carry as u32;
            }
        }
        let mut res = Self { limbs: out };
        res.trim();
        res
    }

    fn rem(&self, modulus: &Self) -> Self {
        if modulus.is_zero() {
            return Self::zero();
        }
        if self.cmp_val(modulus) == std::cmp::Ordering::Less {
            return self.clone();
        }
        let mut r = Self::zero();
        let bits = self.bit_len();
        for idx in (0..bits).rev() {
            r.shl1();
            if self.get_bit(idx) {
                if r.limbs.is_empty() {
                    r.limbs.push(1);
                } else {
                    r.limbs[0] |= 1;
                }
            }
            if r.cmp_val(modulus) != std::cmp::Ordering::Less {
                r.sub_assign(modulus);
            }
        }
        r
    }

    fn mod_pow(&self, exp: &Self, modulus: &Self) -> Self {
        let mut result = Self::one();
        let mut base = self.rem(modulus);
        let bits = exp.bit_len();
        for idx in 0..bits {
            if exp.get_bit(idx) {
                result = result.mul(&base).rem(modulus);
            }
            base = base.mul(&base).rem(modulus);
        }
        result
    }
}

/// Spotify Connect Zeroconf 768-bit Diffie-Hellman key pair.
#[derive(Clone)]
pub struct DhKeyPair {
    private_key: Vec<u8>,
    public_key: Vec<u8>,
}

impl fmt::Debug for DhKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DhKeyPair")
            .field("private_key", &"<redacted>")
            .field("public_key_len", &self.public_key.len())
            .finish()
    }
}

impl DhKeyPair {
    pub fn generate() -> Self {
        let priv_bytes = random_bytes(95);
        Self::from_private_bytes(priv_bytes)
    }

    pub fn from_private_bytes(mut private_key: Vec<u8>) -> Self {
        if private_key.is_empty() || private_key.iter().all(|&b| b == 0) {
            private_key = vec![1u8; 32];
        }
        let prime = BigUint::from_be_bytes(&DH_PRIME_BE);
        let g = BigUint::from_u32(2);
        let exp = BigUint::from_be_bytes(&private_key);
        let pub_val = g.mod_pow(&exp, &prime);
        let public_key = pub_val.to_be_bytes_padded(96);
        Self {
            private_key,
            public_key,
        }
    }

    pub fn public_key_bytes(&self) -> &[u8] {
        &self.public_key
    }

    pub fn public_key_base64(&self) -> String {
        base64_encode(&self.public_key)
    }

    /// Computes the big-endian shared secret `peer_pub ^ private_key mod P` without leading zeros,
    /// validating `1 < peer_pub < P - 1` against small-subgroup / trivial-key attacks.
    pub fn shared_secret(&self, peer_public_key: &[u8]) -> Result<Vec<u8>> {
        if peer_public_key.is_empty() {
            return Err(Error::Auth("Empty peer Diffie-Hellman public key".into()));
        }
        let prime = BigUint::from_be_bytes(&DH_PRIME_BE);
        let mut p_minus_one = prime.clone();
        p_minus_one.sub_assign(&BigUint::one());

        let peer = BigUint::from_be_bytes(peer_public_key);
        if peer.cmp_val(&BigUint::one()) != std::cmp::Ordering::Greater
            || peer.cmp_val(&p_minus_one) != std::cmp::Ordering::Less
        {
            return Err(Error::Auth("Diffie-Hellman peer key out of valid range (1 < peer < P - 1)".into()));
        }
        let exp = BigUint::from_be_bytes(&self.private_key);
        let shared = peer.mod_pow(&exp, &prime);
        Ok(shared.to_be_bytes())
    }
}

// ============================================================================
// Spotifast-compatible Zeroconf Outer & Inner Credential Decryption
// ============================================================================

/// Parsed Spotify reusable credential extracted from the inner `addUser` blob.
#[derive(Clone, PartialEq, Eq)]
pub struct SpotifyCredential {
    pub username: String,
    pub auth_type: u32,
    pub auth_data: Vec<u8>,
}

impl fmt::Debug for SpotifyCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpotifyCredential")
            .field("username", &self.username)
            .field("auth_type", &self.auth_type)
            .field("auth_data", &"<redacted>")
            .finish()
    }
}

fn write_varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(0x80 | (value & 0x7F) as u8);
        value >>= 7;
    }
    out.push(value as u8);
}

fn write_varbytes(out: &mut Vec<u8>, value: &[u8]) {
    write_varint(out, value.len() as u32);
    out.extend_from_slice(value);
}

fn read_u8(data: &[u8], pos: &mut usize) -> Result<u8> {
    if *pos >= data.len() {
        return Err(Error::Decode("Truncated tag byte in inner blob".into()));
    }
    let b = data[*pos];
    *pos += 1;
    Ok(b)
}

fn read_varint(data: &[u8], pos: &mut usize) -> Result<u32> {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        if *pos >= data.len() || shift >= 28 {
            return Err(Error::Decode("Truncated or oversized varint in inner blob".into()));
        }
        let b = data[*pos];
        *pos += 1;
        result |= ((b & 0x7F) as u32) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
}

fn read_varbytes<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let len = read_varint(data, pos)? as usize;
    if *pos + len > data.len() {
        return Err(Error::Decode("Truncated byte field in inner blob".into()));
    }
    let slice = &data[*pos..*pos + len];
    *pos += len;
    Ok(slice)
}

fn derive_inner_blob_key(device_id: &str, username: &str) -> [u8; 24] {
    let secret = sha1(device_id.as_bytes());
    let derived = pbkdf2_hmac_sha1(&secret, username.as_bytes(), 0x100, 20);
    let digest = sha1(&derived);
    let mut key = [0u8; 24];
    key[..20].copy_from_slice(&digest);
    key[20..24].copy_from_slice(&[0, 0, 0, 20]);
    key
}

/// Builds a Spotifast-compatible inner encrypted credential blob (Base64-encoded AES-192-ECB).
pub fn encrypt_inner_credential(cred: &SpotifyCredential, receiver_device_id: &str) -> Result<String> {
    let mut blob = Vec::new();
    write_varint(&mut blob, 0x49);
    write_varbytes(&mut blob, cred.username.as_bytes());
    write_varint(&mut blob, 0x50);
    write_varint(&mut blob, cred.auth_type);
    write_varint(&mut blob, 0x51);
    write_varbytes(&mut blob, &cred.auth_data);

    let padding = 16 - (blob.len() % 16) - 1;
    blob.resize(blob.len() + padding, 0u8);
    blob.push((padding + 1) as u8);

    let length = blob.len();
    for i in 0x10..length {
        blob[i] ^= blob[i - 0x10];
    }

    let key = derive_inner_blob_key(receiver_device_id, &cred.username);
    let encrypted = aes192_ecb_encrypt(&key, &blob)?;
    Ok(base64_encode(&encrypted))
}

/// Decrypts the inner Spotify credential blob using PBKDF2-HMAC-SHA1 + AES-192-ECB +
/// reverse XOR de-obfuscation + varint field parsing (`0x49`, `0x50`, `0x51`).
pub fn decrypt_inner_credential(
    inner_blob_b64: &[u8],
    receiver_device_id: &str,
    username: &str,
) -> Result<SpotifyCredential> {
    let b64_str = std::str::from_utf8(inner_blob_b64)
        .map_err(|_| Error::Auth("Inner credential blob is not UTF-8 base64".into()))?;
    let encrypted = base64_decode(b64_str)?;
    let key = derive_inner_blob_key(receiver_device_id, username);
    let mut blob = aes192_ecb_decrypt(&key, &encrypted)?;

    let length = blob.len();
    if length == 0 {
        return Err(Error::Auth("Empty decrypted inner blob".into()));
    }

    // Reverse forward XOR obfuscation pass (matches librespot Credentials::with_blob)
    for i in (0x10..length).rev() {
        blob[i] ^= blob[i - 0x10];
    }

    // Match librespot/core/src/authentication.rs:137-151:
    // Skip the first tag + byte field (real Spotify clients may put arbitrary binary data
    // and non-0x49 tags there), then read auth_type and auth_data.
    let mut pos = 0usize;
    let _ = read_u8(&blob, &mut pos)?;
    let first_field = read_varbytes(&blob, &mut pos)?;
    let _ = read_u8(&blob, &mut pos)?;
    let auth_type = read_varint(&blob, &mut pos)?;
    let _ = read_u8(&blob, &mut pos)?;
    let auth_data = read_varbytes(&blob, &mut pos)?.to_vec();

    let resolved_username = if !username.is_empty() {
        username.to_string()
    } else {
        String::from_utf8(first_field.to_vec()).unwrap_or_default()
    };

    Ok(SpotifyCredential {
        username: resolved_username,
        auth_type,
        auth_data,
    })
}

/// Encrypts `plaintext` with Spotify Connect Zeroconf outer transport envelope:
/// `base64(iv[16] || AES128-CTR(enc_key, iv, plaintext) || HMAC-SHA1(checksum_key, ciphertext))`.
pub fn encrypt_zeroconf_blob(shared_secret: &[u8], iv: &[u8; 16], plaintext: &[u8]) -> String {
    let sha1_shared = sha1(shared_secret);
    let base_key = &sha1_shared[..16];

    let enc_mac = hmac_sha1(base_key, b"encryption");
    let mut enc_key = [0u8; 16];
    enc_key.copy_from_slice(&enc_mac[..16]);

    let encrypted = aes128_ctr(&enc_key, iv, plaintext);

    let checksum_key = hmac_sha1(base_key, b"checksum");
    let checksum = hmac_sha1(&checksum_key, &encrypted);

    let mut signed = Vec::with_capacity(16 + encrypted.len() + 20);
    signed.extend_from_slice(iv);
    signed.extend_from_slice(&encrypted);
    signed.extend_from_slice(&checksum);
    base64_encode(&signed)
}

/// Verifies HMAC-SHA1 checksum and decrypts the outer Spotify Connect Zeroconf `addUser` blob.
pub fn decrypt_zeroconf_blob(shared_secret: &[u8], blob_b64: &str) -> Result<Vec<u8>> {
    let raw = base64_decode(blob_b64)?;
    if raw.len() < 16 + 20 {
        return Err(Error::Auth("Zeroconf blob too short".into()));
    }
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&raw[..16]);
    let ciphertext = &raw[16..raw.len() - 20];
    let expected_mac = &raw[raw.len() - 20..];

    let sha1_shared = sha1(shared_secret);
    let base_key = &sha1_shared[..16];

    let checksum_key = hmac_sha1(base_key, b"checksum");
    let computed_mac = hmac_sha1(&checksum_key, ciphertext);
    if !ct_eq(&computed_mac, expected_mac) {
        return Err(Error::Auth("Zeroconf blob HMAC-SHA1 checksum mismatch".into()));
    }

    let enc_mac = hmac_sha1(base_key, b"encryption");
    let mut enc_key = [0u8; 16];
    enc_key.copy_from_slice(&enc_mac[..16]);

    Ok(aes128_ctr(&enc_key, &iv, ciphertext))
}

// ============================================================================
// Configuration & Events
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroconfConfig {
    pub device_id: String,
    pub remote_name: String,
    pub port: u16,
    pub cpath: String,
}

impl Default for ZeroconfConfig {
    fn default() -> Self {
        let remote_name = "SpotiRust TV".to_string();
        let device_id = sha1_hex(remote_name.as_bytes());
        Self {
            device_id,
            remote_name,
            port: 4070,
            cpath: "/zc".to_string(),
        }
    }
}

impl ZeroconfConfig {
    pub fn normalized_cpath(&self) -> String {
        if self.cpath.starts_with('/') {
            self.cpath.clone()
        } else {
            format!("/{}", self.cpath)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveConnectUser {
    pub username: String,
    pub device_name: String,
    pub credential: SpotifyCredential,
    pub connected_epoch_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectEvent {
    UserAdded(ActiveConnectUser),
    UsersReset,
}

// ============================================================================
// Pure-std mDNS Packet Builder, Bounded Parser & Query Responder
// ============================================================================

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
const CLASS_IN_FLUSH: u16 = 0x8001;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdnsQuestion {
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
}

impl MdnsQuestion {
    /// Returns true if the RFC 6762 unicast-response (QU) bit (`0x8000`) is set.
    pub fn wants_unicast(&self) -> bool {
        (self.qclass & 0x8000) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdnsRecord {
    Ptr {
        name: String,
        target: String,
        ttl: u32,
    },
    Srv {
        name: String,
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
        ttl: u32,
    },
    Txt {
        name: String,
        entries: Vec<(String, String)>,
        ttl: u32,
    },
    A {
        name: String,
        addr: Ipv4Addr,
        ttl: u32,
    },
    Other {
        name: String,
        rtype: u16,
        rdata: Vec<u8>,
        ttl: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdnsPacket {
    pub id: u16,
    pub flags: u16,
    pub questions: Vec<MdnsQuestion>,
    pub answers: Vec<MdnsRecord>,
    pub additionals: Vec<MdnsRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredConnectDevice {
    pub instance_name: String,
    pub host_name: String,
    pub address: Option<Ipv4Addr>,
    pub port: u16,
    pub cpath: String,
    pub version: String,
    pub stack: String,
}

fn encode_dns_name(out: &mut Vec<u8>, name: &str) {
    let trimmed = name.trim_end_matches('.');
    for label in trimmed.split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        let len = bytes.len().min(63);
        out.push(len as u8);
        out.extend_from_slice(&bytes[..len]);
    }
    out.push(0);
}

fn decode_dns_name(packet: &[u8], offset: &mut usize) -> Result<String> {
    let mut out = String::with_capacity(64);
    let mut pos = *offset;
    let mut jumped = false;
    let mut hops = 0usize;

    loop {
        if pos >= packet.len() {
            return Err(Error::Decode("Truncated DNS name".into()));
        }
        let len = packet[pos];
        if len == 0 {
            if !jumped {
                *offset = pos + 1;
            }
            break;
        }
        if (len & 0xC0) == 0xC0 {
            if pos + 1 >= packet.len() {
                return Err(Error::Decode("Truncated DNS compression pointer".into()));
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (packet[pos + 1] as usize);
            if !jumped {
                *offset = pos + 2;
                jumped = true;
            }
            hops += 1;
            if hops > 32 {
                return Err(Error::Decode("DNS compression pointer loop".into()));
            }
            pos = ptr;
            continue;
        }
        let label_len = len as usize;
        pos += 1;
        if pos + label_len > packet.len() {
            return Err(Error::Decode("Truncated DNS label".into()));
        }
        match std::str::from_utf8(&packet[pos..pos + label_len]) {
            Ok(s) => out.push_str(s),
            Err(_) => out.push_str(&String::from_utf8_lossy(&packet[pos..pos + label_len])),
        }
        out.push('.');
        pos += label_len;
    }

    if out.is_empty() {
        out.push('.');
    }
    Ok(out)
}

fn write_rr_header(out: &mut Vec<u8>, name: &str, rtype: u16, rclass: u16, ttl: u32, rdata: &[u8]) {
    encode_dns_name(out, name);
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&rclass.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
}

fn sanitize_mdns_label(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == ' ' {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "SpotiRustTV".to_string()
    } else {
        out
    }
}

fn sanitize_hostname(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == ' ' || ch == '-' || ch == '_') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "spotirust-tv".to_string()
    } else {
        out
    }
}

/// Builds a complete RFC 6762 mDNS announcement packet for `_spotify-connect._tcp.local.`.
pub fn build_spotify_connect_announcement(config: &ZeroconfConfig, host_ip: Ipv4Addr) -> Vec<u8> {
    build_spotify_connect_response_opts(config, host_ip, 0, 120, true)
}

/// Builds an mDNS response packet with explicit DNS transaction `id` (0 for multicast,
/// copied query `id` for unicast / legacy unicast responses per RFC 6762 §6.7).
pub fn build_spotify_connect_response(
    config: &ZeroconfConfig,
    host_ip: Ipv4Addr,
    id: u16,
) -> Vec<u8> {
    build_spotify_connect_response_opts(config, host_ip, id, 120, true)
}

fn build_spotify_connect_response_opts(
    config: &ZeroconfConfig,
    host_ip: Ipv4Addr,
    id: u16,
    ttl: u32,
    cache_flush: bool,
) -> Vec<u8> {
    let instance_label = sanitize_mdns_label(&config.remote_name);
    let instance_fqdn = format!("{}.{}", instance_label, SERVICE_TYPE);
    let host_fqdn = format!("{}.local.", sanitize_hostname(&config.remote_name));
    let cpath = config.normalized_cpath();
    let unique_class = if cache_flush { CLASS_IN_FLUSH } else { CLASS_IN };

    let mut pkt = Vec::with_capacity(256);
    pkt.extend_from_slice(&id.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());

    let mut ptr_rdata = Vec::new();
    encode_dns_name(&mut ptr_rdata, &instance_fqdn);
    write_rr_header(&mut pkt, SERVICE_TYPE, TYPE_PTR, CLASS_IN, ttl, &ptr_rdata);

    let mut srv_rdata = Vec::new();
    srv_rdata.extend_from_slice(&0u16.to_be_bytes());
    srv_rdata.extend_from_slice(&0u16.to_be_bytes());
    srv_rdata.extend_from_slice(&config.port.to_be_bytes());
    encode_dns_name(&mut srv_rdata, &host_fqdn);
    write_rr_header(&mut pkt, &instance_fqdn, TYPE_SRV, unique_class, ttl, &srv_rdata);

    let txt_fields = [
        format!("CPath={}", cpath),
        "VERSION=1.0".to_string(),
        "Stack=SP".to_string(),
    ];
    let mut txt_rdata = Vec::new();
    for entry in &txt_fields {
        let bytes = entry.as_bytes();
        let len = bytes.len().min(255);
        txt_rdata.push(len as u8);
        txt_rdata.extend_from_slice(&bytes[..len]);
    }
    write_rr_header(&mut pkt, &instance_fqdn, TYPE_TXT, unique_class, ttl, &txt_rdata);

    write_rr_header(
        &mut pkt,
        &host_fqdn,
        TYPE_A,
        unique_class,
        ttl,
        &host_ip.octets(),
    );

    pkt
}

/// Parses an mDNS / DNS wire-format packet with bounded record counts (<= 64 per section)
/// and no untrusted `Vec::with_capacity` allocations.
pub fn parse_mdns_packet(data: &[u8]) -> Result<MdnsPacket> {
    if data.len() < 12 {
        return Err(Error::Decode("mDNS packet shorter than 12-byte header".into()));
    }
    let id = u16::from_be_bytes([data[0], data[1]]);
    let flags = u16::from_be_bytes([data[2], data[3]]);
    let qdcount = u16::from_be_bytes([data[4], data[5]]) as usize;
    let ancount = u16::from_be_bytes([data[6], data[7]]) as usize;
    let nscount = u16::from_be_bytes([data[8], data[9]]) as usize;
    let arcount = u16::from_be_bytes([data[10], data[11]]) as usize;

    if qdcount > MAX_MDNS_RECORDS
        || ancount > MAX_MDNS_RECORDS
        || nscount > MAX_MDNS_RECORDS
        || arcount > MAX_MDNS_RECORDS
    {
        return Err(Error::Decode("mDNS section record count exceeds bound (64)".into()));
    }

    let mut offset = 12usize;
    let mut questions = Vec::new();
    for _ in 0..qdcount {
        let name = decode_dns_name(data, &mut offset)?;
        if offset + 4 > data.len() {
            return Err(Error::Decode("Truncated mDNS question".into()));
        }
        let qtype = u16::from_be_bytes([data[offset], data[offset + 1]]);
        // Preserve bit 0x8000 (QU unicast-response bit, RFC 6762 §5.4)
        let qclass = u16::from_be_bytes([data[offset + 2], data[offset + 3]]);
        offset += 4;
        questions.push(MdnsQuestion { name, qtype, qclass });
    }

    let mut answers = Vec::new();
    for _ in 0..ancount {
        answers.push(parse_rr(data, &mut offset)?);
    }

    for _ in 0..nscount {
        let _ = parse_rr(data, &mut offset)?;
    }

    let mut additionals = Vec::new();
    for _ in 0..arcount {
        additionals.push(parse_rr(data, &mut offset)?);
    }

    Ok(MdnsPacket {
        id,
        flags,
        questions,
        answers,
        additionals,
    })
}

fn parse_rr(data: &[u8], offset: &mut usize) -> Result<MdnsRecord> {
    let name = decode_dns_name(data, offset)?;
    if *offset + 10 > data.len() {
        return Err(Error::Decode("Truncated mDNS resource record header".into()));
    }
    let rtype = u16::from_be_bytes([data[*offset], data[*offset + 1]]);
    let _rclass = u16::from_be_bytes([data[*offset + 2], data[*offset + 3]]) & 0x7FFF;
    let ttl = u32::from_be_bytes([
        data[*offset + 4],
        data[*offset + 5],
        data[*offset + 6],
        data[*offset + 7],
    ]);
    let rdlen = u16::from_be_bytes([data[*offset + 8], data[*offset + 9]]) as usize;
    *offset += 10;
    if *offset + rdlen > data.len() {
        return Err(Error::Decode("Truncated mDNS RDATA".into()));
    }
    let rdata_start = *offset;
    let rdata_end = rdata_start + rdlen;
    *offset = rdata_end;

    match rtype {
        TYPE_PTR => {
            let mut ptr_off = rdata_start;
            let target = decode_dns_name(data, &mut ptr_off)?;
            Ok(MdnsRecord::Ptr { name, target, ttl })
        }
        TYPE_SRV => {
            if rdlen < 6 {
                return Err(Error::Decode("Truncated SRV RDATA".into()));
            }
            let priority = u16::from_be_bytes([data[rdata_start], data[rdata_start + 1]]);
            let weight = u16::from_be_bytes([data[rdata_start + 2], data[rdata_start + 3]]);
            let port = u16::from_be_bytes([data[rdata_start + 4], data[rdata_start + 5]]);
            let mut target_off = rdata_start + 6;
            let target = decode_dns_name(data, &mut target_off)?;
            Ok(MdnsRecord::Srv {
                name,
                priority,
                weight,
                port,
                target,
                ttl,
            })
        }
        TYPE_TXT => {
            let mut entries = Vec::new();
            let mut pos = rdata_start;
            while pos < rdata_end {
                let slen = data[pos] as usize;
                pos += 1;
                if pos + slen > rdata_end {
                    break;
                }
                let raw_entry = String::from_utf8_lossy(&data[pos..pos + slen]).into_owned();
                pos += slen;
                if let Some(eq) = raw_entry.find('=') {
                    entries.push((raw_entry[..eq].to_string(), raw_entry[eq + 1..].to_string()));
                } else if !raw_entry.is_empty() {
                    entries.push((raw_entry, String::new()));
                }
            }
            Ok(MdnsRecord::Txt { name, entries, ttl })
        }
        TYPE_A => {
            if rdlen != 4 {
                return Err(Error::Decode("Invalid A record length".into()));
            }
            let addr = Ipv4Addr::new(
                data[rdata_start],
                data[rdata_start + 1],
                data[rdata_start + 2],
                data[rdata_start + 3],
            );
            Ok(MdnsRecord::A { name, addr, ttl })
        }
        _ => Ok(MdnsRecord::Other {
            name,
            rtype,
            rdata: data[rdata_start..rdata_end].to_vec(),
            ttl,
        }),
    }
}

/// Extracts a `_spotify-connect._tcp.local.` service advertisement from a parsed mDNS packet.
pub fn extract_spotify_connect_service(packet: &MdnsPacket) -> Option<DiscoveredConnectDevice> {
    let all_records: Vec<&MdnsRecord> = packet
        .answers
        .iter()
        .chain(packet.additionals.iter())
        .collect();

    let mut instance_fqdn: Option<String> = None;
    for rec in &all_records {
        if let MdnsRecord::Ptr { name, target, .. } = rec {
            if name.eq_ignore_ascii_case(SERVICE_TYPE) {
                instance_fqdn = Some(target.clone());
                break;
            }
        }
    }
    let fqdn = instance_fqdn?;

    let mut host_name = String::new();
    let mut port = 0u16;
    let mut cpath = "/zc".to_string();
    let mut version = String::new();
    let mut stack = String::new();
    let mut address = None;

    for rec in &all_records {
        match rec {
            MdnsRecord::Srv {
                name,
                port: p,
                target,
                ..
            } if name.eq_ignore_ascii_case(&fqdn) => {
                port = *p;
                host_name = target.clone();
            }
            MdnsRecord::Txt { name, entries, .. } if name.eq_ignore_ascii_case(&fqdn) => {
                for (k, v) in entries {
                    if k.eq_ignore_ascii_case("CPath") {
                        cpath = v.clone();
                    } else if k.eq_ignore_ascii_case("VERSION") {
                        version = v.clone();
                    } else if k.eq_ignore_ascii_case("Stack") {
                        stack = v.clone();
                    }
                }
            }
            _ => {}
        }
    }

    if !host_name.is_empty() {
        for rec in &all_records {
            if let MdnsRecord::A { name, addr, .. } = rec {
                if name.eq_ignore_ascii_case(&host_name) {
                    address = Some(*addr);
                    break;
                }
            }
        }
    }

    let instance_name = fqdn.split('.').next().unwrap_or("SpotiRust TV").to_string();

    Some(DiscoveredConnectDevice {
        instance_name,
        host_name,
        address,
        port,
        cpath,
        version,
        stack,
    })
}

/// Checks whether an incoming mDNS query targets `_spotify-connect._tcp.local.` (or our instance/host)
/// and returns a full mDNS response packet if so.
/// Zero-allocation fast-path check on raw mDNS header bytes:
/// rejects truncated packets, responses (QR bit = 1), and packets with `qdcount == 0`
/// before allocating any `MdnsPacket` / `String` structures.
#[inline]
fn is_mdns_query_header(packet: &[u8]) -> bool {
    if packet.len() < 12 {
        return false;
    }
    // QR bit (MSB of byte 2) == 0 for queries, 1 for responses
    if (packet[2] & 0x80) != 0 {
        return false;
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);
    qdcount > 0
}

pub fn respond_to_mdns_query(
    query: &[u8],
    config: &ZeroconfConfig,
    host_ip: Ipv4Addr,
) -> Option<Vec<u8>> {
    if !is_mdns_query_header(query) {
        return None;
    }
    let parsed = parse_mdns_packet(query).ok()?;
    // Ignore responses (QR bit = 0x8000)
    if (parsed.flags & 0x8000) != 0 {
        return None;
    }
    let instance_fqdn = format!("{}.{}", sanitize_mdns_label(&config.remote_name), SERVICE_TYPE);
    let host_fqdn = format!("{}.local.", sanitize_hostname(&config.remote_name));

    let matches = parsed.questions.iter().any(|q| {
        let is_service = q.name.eq_ignore_ascii_case(SERVICE_TYPE)
            && (q.qtype == TYPE_PTR || q.qtype == TYPE_ANY);
        let is_instance = q.name.eq_ignore_ascii_case(&instance_fqdn)
            && (q.qtype == TYPE_SRV || q.qtype == TYPE_TXT || q.qtype == TYPE_ANY);
        let is_host = q.name.eq_ignore_ascii_case(&host_fqdn)
            && (q.qtype == TYPE_A || q.qtype == TYPE_ANY);
        is_service || is_instance || is_host
    });

    if matches {
        Some(build_spotify_connect_announcement(config, host_ip))
    } else {
        None
    }
}

/// Checks an incoming mDNS query and returns `(response_packet, target_addr)`.
/// If any matching question sets the QU bit (`0x8000`) or `src.port() != 5353` (legacy unicast,
/// RFC 6762 §6.7), responds unicast to `src` with the original query `id`; otherwise responds
/// multicast to `224.0.0.251:5353` with `id = 0`.
pub fn respond_to_mdns_query_for_peer(
    query: &[u8],
    config: &ZeroconfConfig,
    host_ip: Ipv4Addr,
    src: SocketAddr,
) -> Option<(Vec<u8>, SocketAddr)> {
    if !is_mdns_query_header(query) {
        return None;
    }
    let parsed = parse_mdns_packet(query).ok()?;
    if (parsed.flags & 0x8000) != 0 {
        return None;
    }
    let instance_fqdn = format!("{}.{}", sanitize_mdns_label(&config.remote_name), SERVICE_TYPE);
    let host_fqdn = format!("{}.local.", sanitize_hostname(&config.remote_name));

    let mut matched = false;
    let mut qu_requested = false;
    for q in &parsed.questions {
        let is_service = q.name.eq_ignore_ascii_case(SERVICE_TYPE)
            && (q.qtype == TYPE_PTR || q.qtype == TYPE_ANY);
        let is_instance = q.name.eq_ignore_ascii_case(&instance_fqdn)
            && (q.qtype == TYPE_SRV || q.qtype == TYPE_TXT || q.qtype == TYPE_ANY);
        let is_host = q.name.eq_ignore_ascii_case(&host_fqdn)
            && (q.qtype == TYPE_A || q.qtype == TYPE_ANY);
        if is_service || is_instance || is_host {
            matched = true;
            if q.wants_unicast() {
                qu_requested = true;
            }
        }
    }
    if !matched {
        return None;
    }
    let legacy_unicast = src.port() != MDNS_PORT;
    if legacy_unicast {
        // RFC 6762 §6.7: legacy unicast responses MUST cap TTL <= 10s and clear cache-flush bit
        Some((
            build_spotify_connect_response_opts(config, host_ip, parsed.id, 10, false),
            src,
        ))
    } else if qu_requested {
        Some((
            build_spotify_connect_response_opts(config, host_ip, parsed.id, 120, true),
            src,
        ))
    } else {
        let target = SocketAddr::from((MDNS_MULTICAST_ADDR, MDNS_PORT));
        Some((
            build_spotify_connect_response_opts(config, host_ip, 0, 120, true),
            target,
        ))
    }
}

// ============================================================================
// Pure-std mDNS UDP Multicast Broadcaster with SO_REUSEADDR / SO_REUSEPORT
// ============================================================================

#[cfg(unix)]
fn bind_reusable_udp_5353() -> Option<UdpSocket> {
    use std::os::raw::{c_int, c_void};
    use std::os::unix::io::FromRawFd;

    const AF_INET: c_int = 2;
    const SOCK_DGRAM: c_int = 2;
    const SOL_SOCKET: c_int = 1;
    const SO_REUSEADDR: c_int = 2;
    const SO_REUSEPORT: c_int = 15;

    #[repr(C)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: u32,
        sin_zero: [u8; 8],
    }

    extern "C" {
        fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
        fn setsockopt(
            sockfd: c_int,
            level: c_int,
            optname: c_int,
            optval: *const c_void,
            optlen: u32,
        ) -> c_int;
        fn bind(sockfd: c_int, addr: *const SockAddrIn, addrlen: u32) -> c_int;
        fn close(fd: c_int) -> c_int;
    }

    unsafe {
        let fd = socket(AF_INET, SOCK_DGRAM, 0);
        if fd < 0 {
            return None;
        }
        let one: c_int = 1;
        let _ = setsockopt(
            fd,
            SOL_SOCKET,
            SO_REUSEADDR,
            (&one as *const c_int) as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        );
        let _ = setsockopt(
            fd,
            SOL_SOCKET,
            SO_REUSEPORT,
            (&one as *const c_int) as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        );
        let addr = SockAddrIn {
            sin_family: AF_INET as u16,
            sin_port: MDNS_PORT.to_be(),
            sin_addr: 0,
            sin_zero: [0u8; 8],
        };
        if bind(
            fd,
            &addr as *const SockAddrIn,
            std::mem::size_of::<SockAddrIn>() as u32,
        ) < 0
        {
            close(fd);
            return None;
        }
        Some(UdpSocket::from_raw_fd(fd))
    }
}

#[cfg(not(unix))]
fn bind_reusable_udp_5353() -> Option<UdpSocket> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, MDNS_PORT)).ok()
}

/// Blocks up to `timeout_ms` waiting for `listener` to become readable using POSIX `poll()`,
/// avoiding 10ms busy-sleep wakeups and giving immediate kernel-driven accept latency on webOS 3.5.
#[cfg(unix)]
pub(crate) fn poll_listener_readable(listener: &TcpListener, timeout_ms: i32) -> bool {
    use std::os::raw::c_int;
    use std::os::unix::io::AsRawFd;

    const POLLIN: i16 = 0x0001;

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    extern "C" {
        fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
    }

    loop {
        let mut pfd = PollFd {
            fd: listener.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        let rc = unsafe { poll(&mut pfd as *mut PollFd, 1, timeout_ms) };
        if rc >= 0 {
            return rc > 0;
        }
        // EINTR = 4 on Linux/webOS: retry immediately; on persistent errors (EBADF/ENOMEM),
        // back off 20ms so we never busy-spin at 100% CPU.
        if std::io::Error::last_os_error().raw_os_error() == Some(4) {
            continue;
        }
        thread::sleep(Duration::from_millis(20));
        return false;
    }
}

#[cfg(not(unix))]
pub(crate) fn poll_listener_readable(_listener: &TcpListener, timeout_ms: i32) -> bool {
    let ms = (timeout_ms.max(1) as u64).min(15);
    thread::sleep(Duration::from_millis(ms));
    false
}

pub struct MdnsBroadcaster {
    socket: Option<UdpSocket>,
    config: ZeroconfConfig,
    host_ip: Ipv4Addr,
    packet: Vec<u8>,
}

impl MdnsBroadcaster {
    /// Creates an mDNS broadcaster for `224.0.0.251:5353` with `SO_REUSEADDR`/`SO_REUSEPORT`
    /// set prior to `bind()` so `avahi-daemon` on webOS 3.5 does not block binding.
    pub fn new(config: &ZeroconfConfig, host_ip: Ipv4Addr) -> Self {
        let packet = build_spotify_connect_announcement(config, host_ip);
        let socket = bind_reusable_udp_5353()
            .or_else(|| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok());
        if let Some(ref sock) = socket {
            let _ = sock.set_nonblocking(true);
            let _ = sock.set_multicast_ttl_v4(255);
            let _ = sock.join_multicast_v4(&MDNS_MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED);
        }
        Self {
            socket,
            config: config.clone(),
            host_ip,
            packet,
        }
    }

    pub fn is_bound(&self) -> bool {
        self.socket.is_some()
    }

    pub fn announcement_packet(&self) -> &[u8] {
        &self.packet
    }

    pub fn announce_once(&self) -> bool {
        if let Some(ref sock) = self.socket {
            let target = SocketAddr::from((MDNS_MULTICAST_ADDR, MDNS_PORT));
            sock.send_to(&self.packet, target).is_ok()
        } else {
            false
        }
    }

    /// Inspects an incoming mDNS query packet and returns a response if it asks for `_spotify-connect._tcp.local.`.
    pub fn respond_to_query(&self, query: &[u8]) -> Option<Vec<u8>> {
        respond_to_mdns_query(query, &self.config, self.host_ip)
    }

    /// Non-blocking poll of the mDNS UDP socket: drains up to 16 pending queries
    /// and sends unicast (QU / legacy unicast) or multicast responses for matching queries.
    pub fn poll_once(&self) -> usize {
        let sock = match self.socket.as_ref() {
            Some(s) => s,
            None => return 0,
        };
        let mut buf = [0u8; 1500];
        let mut responded = 0usize;
        for _ in 0..16 {
            match sock.recv_from(&mut buf) {
                Ok((n, src)) => {
                    if let Some((resp, target)) =
                        respond_to_mdns_query_for_peer(&buf[..n], &self.config, self.host_ip, src)
                    {
                        if sock.send_to(&resp, target).is_ok() {
                            responded += 1;
                        }
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        responded
    }
}

// ============================================================================
// Pure-std HTTP `/zc` Server
// ============================================================================

type EventCallback = Arc<dyn Fn(&ConnectEvent) + Send + Sync>;

struct ServerInner {
    config: ZeroconfConfig,
    dh: DhKeyPair,
    client_id: String,
    active_user: Option<ActiveConnectUser>,
    events: Vec<ConnectEvent>,
    on_event: Option<EventCallback>,
}

pub struct ZeroconfServer {
    addr: SocketAddr,
    inner: Arc<Mutex<ServerInner>>,
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ZeroconfServer {
    pub fn start(mut config: ZeroconfConfig, bind_ip: Ipv4Addr, client_id: String) -> Result<Self> {
        let listener = TcpListener::bind((bind_ip, config.port))?;
        let addr = listener.local_addr()?;
        config.port = addr.port();
        listener.set_nonblocking(true)?;

        let inner = Arc::new(Mutex::new(ServerInner {
            config,
            dh: DhKeyPair::generate(),
            client_id,
            active_user: None,
            events: Vec::new(),
            on_event: None,
        }));
        let stop_flag = Arc::new(AtomicBool::new(false));

        struct ZcWorkerGuard(Arc<AtomicUsize>);
        impl Drop for ZcWorkerGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let worker_inner = Arc::clone(&inner);
        let worker_stop = Arc::clone(&stop_flag);
        let worker = thread::spawn(move || {
            let active_workers = Arc::new(AtomicUsize::new(0));
            while !worker_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        if active_workers.load(Ordering::SeqCst) >= MAX_CONCURRENT_ZC_WORKERS {
                            send_http_response(
                                &mut stream,
                                503,
                                "Service Unavailable",
                                &json_status(202, "ERROR-BUSY", 0),
                            );
                            continue;
                        }
                        active_workers.fetch_add(1, Ordering::SeqCst);
                        let wg = Arc::clone(&active_workers);
                        let inner_ref = Arc::clone(&worker_inner);
                        thread::spawn(move || {
                            let _guard = ZcWorkerGuard(wg);
                            handle_http_connection(&mut stream, &inner_ref);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        let _ = poll_listener_readable(&listener, 50);
                    }
                    Err(_) => {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        });

        Ok(Self {
            addr,
            inner,
            stop_flag,
            worker: Some(worker),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn public_key_base64(&self) -> String {
        self.inner
            .lock()
            .map(|g| g.dh.public_key_base64())
            .unwrap_or_default()
    }

    pub fn active_user(&self) -> Option<ActiveConnectUser> {
        self.inner.lock().ok().and_then(|g| g.active_user.clone())
    }

    pub fn take_events(&self) -> Vec<ConnectEvent> {
        if let Ok(mut g) = self.inner.lock() {
            std::mem::take(&mut g.events)
        } else {
            Vec::new()
        }
    }

    pub fn set_event_callback<F>(&self, cb: F)
    where
        F: Fn(&ConnectEvent) + Send + Sync + 'static,
    {
        if let Ok(mut g) = self.inner.lock() {
            g.on_event = Some(Arc::new(cb));
        }
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ZeroconfServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn push_bounded_event(events: &mut Vec<ConnectEvent>, ev: ConnectEvent) {
    if events.len() >= MAX_EVENT_QUEUE {
        events.remove(0);
    }
    events.push(ev);
}

fn handle_http_connection(stream: &mut TcpStream, inner: &Arc<Mutex<ServerInner>>) {
    let req = match read_http_request(stream) {
        Ok(r) => r,
        Err(HttpReadError::TooLarge) => {
            send_http_response(
                stream,
                413,
                "Payload Too Large",
                &json_status(202, "ERROR-PAYLOAD-TOO-LARGE", 0),
            );
            return;
        }
        Err(HttpReadError::Timeout) => {
            send_http_response(
                stream,
                408,
                "Request Timeout",
                &json_status(202, "ERROR-TIMEOUT", 0),
            );
            return;
        }
        Err(HttpReadError::Io) => return,
    };

    let (status_code, status_text, body_json, pending_callback) = {
        let mut guard = match inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let expected_path = guard.config.normalized_cpath();
        if req.path != expected_path && req.path != "/zc" {
            (404, "Not Found", json_status(204, "ERROR-NOT-FOUND", 0), None)
        } else {
            let mut params = parse_query_params(&req.query);
            if req.method == "POST" {
                params.extend(parse_query_params(&req.body));
            }
            let action = get_param(&params, "action").unwrap_or("");
            match (req.method.as_str(), action) {
                ("GET", "getInfo") => (200, "OK", build_get_info_json(&guard), None),
                ("POST", "addUser") => {
                    let (code, text, body, ev_opt) = handle_add_user(&mut guard, &params);
                    let cb = ev_opt.and_then(|ev| guard.on_event.clone().map(|f| (f, ev)));
                    (code, text, body, cb)
                }
                ("POST", "resetUsers") => {
                    guard.active_user = None;
                    let ev = ConnectEvent::UsersReset;
                    push_bounded_event(&mut guard.events, ev.clone());
                    let cb = guard.on_event.clone().map(|f| (f, ev));
                    (200, "OK", json_status(101, "ERROR-OK", 0), cb)
                }
                _ => (
                    400,
                    "Bad Request",
                    json_status(202, "ERROR-INVALID-ARGUMENTS", 0),
                    None,
                ),
            }
        }
    };

    // Invoke callback AFTER releasing Mutex<ServerInner> to prevent re-entrant deadlocks
    if let Some((cb, ev)) = pending_callback {
        cb(&ev);
    }

    send_http_response(stream, status_code, status_text, &body_json);
}

fn send_http_response(stream: &mut TcpStream, status_code: u16, status_text: &str, body_json: &str) {
    let response = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status_code,
        status_text,
        body_json.len(),
        body_json
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn build_get_info_json(inner: &ServerInner) -> String {
    let active_user = inner
        .active_user
        .as_ref()
        .map(|u| u.username.clone())
        .unwrap_or_default();
    let val = JsonValue::object(vec![
        ("status", JsonValue::Number(101.0)),
        ("statusString", JsonValue::String("OK".into())),
        ("spotifyError", JsonValue::Number(0.0)),
        ("version", JsonValue::String("2.9.0".into())),
        ("deviceID", JsonValue::String(inner.config.device_id.clone())),
        ("remoteName", JsonValue::String(inner.config.remote_name.clone())),
        ("activeUser", JsonValue::String(active_user)),
        ("publicKey", JsonValue::String(inner.dh.public_key_base64())),
        ("deviceType", JsonValue::String(DEVICE_TYPE.into())),
        ("libraryVersion", JsonValue::String("spotirust-0.1.0".into())),
        ("resolverVersion", JsonValue::String("1".into())),
        ("groupStatus", JsonValue::String("NONE".into())),
        ("accountReq", JsonValue::String("PREMIUM".into())),
        ("brandDisplayName", JsonValue::String("LG".into())),
        ("modelDisplayName", JsonValue::String("webOS TV".into())),
        ("voiceSupport", JsonValue::String("NO".into())),
        ("availability", JsonValue::String(String::new())),
        ("productID", JsonValue::Number(0.0)),
        ("tokenType", JsonValue::String("default".into())),
        ("clientID", JsonValue::String(inner.client_id.clone())),
        ("scope", JsonValue::String("streaming".into())),
        ("supported_drm_media_formats", JsonValue::Array(Vec::new())),
        ("supported_capabilities", JsonValue::Number(1.0)),
        ("aliases", JsonValue::Array(Vec::new())),
    ]);
    val.to_json_string()
}

fn handle_add_user(
    inner: &mut ServerInner,
    params: &[(String, String)],
) -> (u16, &'static str, String, Option<ConnectEvent>) {
    let username = match get_param(params, "userName") {
        Some(u) if !u.is_empty() => u.to_string(),
        _ => return (400, "Bad Request", json_status(202, "ERROR-INVALID-ARGUMENTS", 0), None),
    };
    let blob_b64 = match get_param(params, "blob") {
        Some(b) if !b.is_empty() => b,
        _ => return (400, "Bad Request", json_status(202, "ERROR-INVALID-ARGUMENTS", 0), None),
    };
    let client_key_b64 = match get_param(params, "clientKey") {
        Some(k) if !k.is_empty() => k,
        _ => return (400, "Bad Request", json_status(202, "ERROR-INVALID-ARGUMENTS", 0), None),
    };
    let device_name = get_param(params, "deviceName")
        .unwrap_or("Spotify Client")
        .to_string();

    let client_key = match base64_decode(client_key_b64) {
        Ok(k) if !k.is_empty() => k,
        _ => return (400, "Bad Request", json_status(202, "ERROR-INVALID-ARGUMENTS", 0), None),
    };

    let shared = match inner.dh.shared_secret(&client_key) {
        Ok(s) => s,
        Err(_) => return (400, "Bad Request", json_status(202, "ERROR-INVALID-ARGUMENTS", 0), None),
    };

    let outer_plaintext = match decrypt_zeroconf_blob(&shared, blob_b64) {
        Ok(pt) => pt,
        Err(_) => return (200, "OK", json_status(102, "ERROR-MAC", 1), None),
    };

    let credential = match decrypt_inner_credential(
        &outer_plaintext,
        &inner.config.device_id,
        &username,
    ) {
        Ok(c) => c,
        Err(_) => return (400, "Bad Request", json_status(203, "ERROR-CHECKSUM-FAILED", 0), None),
    };

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let user = ActiveConnectUser {
        username,
        device_name,
        credential,
        connected_epoch_secs: now,
    };
    inner.active_user = Some(user.clone());
    let ev = ConnectEvent::UserAdded(user);
    push_bounded_event(&mut inner.events, ev.clone());

    (200, "OK", json_status(101, "ERROR-OK", 0), Some(ev))
}

fn json_status(status: i32, status_string: &str, spotify_error: i32) -> String {
    JsonValue::object(vec![
        ("status", JsonValue::Number(status as f64)),
        ("statusString", JsonValue::String(status_string.into())),
        ("spotifyError", JsonValue::Number(spotify_error as f64)),
    ])
    .to_json_string()
}

pub(crate) struct RawHttpRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) body: String,
}

pub(crate) enum HttpReadError {
    TooLarge,
    Timeout,
    Io,
}

pub(crate) fn read_http_request(stream: &mut TcpStream) -> std::result::Result<RawHttpRequest, HttpReadError> {
    let deadline = Instant::now() + HTTP_REQUEST_DEADLINE;
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 1024];
    let header_end;
    loop {
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(r) if !r.is_zero() => r,
            _ => return Err(HttpReadError::Timeout),
        };
        let _ = stream.set_read_timeout(Some(remaining));
        let n = match stream.read(&mut tmp) {
            Ok(0) => return Err(HttpReadError::Io),
            Ok(n) => n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                return Err(HttpReadError::Timeout);
            }
            Err(_) => return Err(HttpReadError::Io),
        };
        let scan_from = buf.len().saturating_sub(3);
        buf.extend_from_slice(&tmp[..n]);
        if let Some(rel) = find_subslice(&buf[scan_from..], b"\r\n\r\n") {
            header_end = scan_from + rel + 4;
            break;
        }
        if buf.len() > MAX_HTTP_HEADER_BYTES {
            return Err(HttpReadError::TooLarge);
        }
    }

    let header_str = String::from_utf8_lossy(&buf[..header_end - 4]).into_owned();
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/");
    let (path, query) = match target.find('?') {
        Some(idx) => (target[..idx].to_string(), target[idx + 1..].to_string()),
        None => (target.to_string(), String::new()),
    };

    let mut content_length: usize = 0;
    let mut is_chunked = false;
    for line in lines {
        if let Some(colon) = line.find(':') {
            let key = line[..colon].trim();
            let val = line[colon + 1..].trim();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().unwrap_or(0);
                if content_length > MAX_HTTP_BODY_BYTES {
                    return Err(HttpReadError::TooLarge);
                }
            } else if key.eq_ignore_ascii_case("transfer-encoding") {
                if val
                    .split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("chunked"))
                {
                    is_chunked = true;
                }
            }
        }
    }

    let body_bytes = if is_chunked {
        read_chunked_body(stream, buf[header_end..].to_vec(), deadline)?
    } else {
        let mut body_bytes = buf[header_end..].to_vec();
        if body_bytes.len() > MAX_HTTP_BODY_BYTES {
            return Err(HttpReadError::TooLarge);
        }
        while body_bytes.len() < content_length {
            let remaining = match deadline.checked_duration_since(Instant::now()) {
                Some(r) if !r.is_zero() => r,
                _ => return Err(HttpReadError::Timeout),
            };
            let _ = stream.set_read_timeout(Some(remaining));
            let n = match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => n,
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::TimedOut
                        || e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    return Err(HttpReadError::Timeout);
                }
                Err(_) => return Err(HttpReadError::Io),
            };
            body_bytes.extend_from_slice(&tmp[..n]);
            if body_bytes.len() > MAX_HTTP_BODY_BYTES {
                return Err(HttpReadError::TooLarge);
            }
        }
        body_bytes.truncate(content_length);
        body_bytes
    };
    let body = String::from_utf8_lossy(&body_bytes).into_owned();

    Ok(RawHttpRequest {
        method,
        path,
        query,
        body,
    })
}

fn read_chunked_body(
    stream: &mut TcpStream,
    mut raw: Vec<u8>,
    deadline: Instant,
) -> std::result::Result<Vec<u8>, HttpReadError> {
    const MAX_RAW_CHUNKED_BYTES: usize = MAX_HTTP_BODY_BYTES * 2 + 4096;
    let mut decoded = Vec::new();
    let mut cursor: usize = 0;
    let mut tmp = [0u8; 1024];

    let read_more = |stream: &mut TcpStream, raw: &mut Vec<u8>, tmp: &mut [u8; 1024]| -> std::result::Result<bool, HttpReadError> {
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(r) if !r.is_zero() => r,
            _ => return Err(HttpReadError::Timeout),
        };
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(tmp) {
            Ok(0) => Ok(false),
            Ok(n) => {
                raw.extend_from_slice(&tmp[..n]);
                if raw.len() > MAX_RAW_CHUNKED_BYTES {
                    return Err(HttpReadError::TooLarge);
                }
                Ok(true)
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                Err(HttpReadError::Timeout)
            }
            Err(_) => Err(HttpReadError::Io),
        }
    };

    loop {
        // Read until chunk-size line CRLF
        let line_end = loop {
            if let Some(rel) = find_subslice(&raw[cursor..], b"\r\n") {
                break cursor + rel;
            }
            if !read_more(stream, &mut raw, &mut tmp)? {
                return Err(HttpReadError::Io);
            }
        };
        let size_line = std::str::from_utf8(&raw[cursor..line_end])
            .map_err(|_| HttpReadError::Io)?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| HttpReadError::Io)?;
        cursor = line_end + 2;
        if chunk_size == 0 {
            break;
        }
        if decoded.len().saturating_add(chunk_size) > MAX_HTTP_BODY_BYTES {
            return Err(HttpReadError::TooLarge);
        }
        let needed = cursor.saturating_add(chunk_size).saturating_add(2);
        while raw.len() < needed {
            if !read_more(stream, &mut raw, &mut tmp)? {
                return Err(HttpReadError::Io);
            }
        }
        decoded.extend_from_slice(&raw[cursor..cursor + chunk_size]);
        cursor += chunk_size;
        if &raw[cursor..cursor + 2] != b"\r\n" {
            return Err(HttpReadError::Io);
        }
        cursor += 2;
    }

    Ok(decoded)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_query_params(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some(eq) = pair.find('=') {
            out.push((url_decode(&pair[..eq]), url_decode(&pair[eq + 1..])));
        } else {
            out.push((url_decode(pair), String::new()));
        }
    }
    out
}

fn get_param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

pub(crate) fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
pub(crate) fn url_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_exchange(addr: SocketAddr, request: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).expect("connect localhost server");
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        let mut split = resp.splitn(2, "\r\n\r\n");
        let headers = split.next().unwrap_or("");
        let body = split.next().unwrap_or("").to_string();
        let status = headers
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        (status, body)
    }

    #[test]
    fn test_pbkdf2_hmac_sha1_rfc6070_and_aes192_ecb_and_inner_blob_round_trip() {
        // RFC 6070 Test Vector 1: password="password", salt="salt", c=1, dkLen=20
        let dk1 = pbkdf2_hmac_sha1(b"password", b"salt", 1, 20);
        assert_eq!(
            dk1,
            [
                0x0c, 0x60, 0xc8, 0x0f, 0x96, 0x1f, 0x0e, 0x71, 0xf3, 0xa9,
                0xb5, 0x24, 0xaf, 0x60, 0x12, 0x06, 0x2f, 0xe0, 0x37, 0xa6,
            ]
        );
        // RFC 6070 Test Vector 2: c=2
        let dk2 = pbkdf2_hmac_sha1(b"password", b"salt", 2, 20);
        assert_eq!(
            dk2,
            [
                0xea, 0x6c, 0x01, 0x4d, 0xc7, 0x2d, 0x6f, 0x8c, 0xcd, 0x1e,
                0xd9, 0x2a, 0xce, 0x1d, 0x41, 0xf0, 0xd8, 0xde, 0x89, 0x57,
            ]
        );

        // FIPS 197 Appendix C.2 AES-192 Encrypt/Decrypt vector
        let key: [u8; 24] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
            0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
            0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17,
        ];
        let pt: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
            0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        ];
        let expected_ct: [u8; 16] = [
            0xdd, 0xa9, 0x7c, 0xa4, 0x86, 0x4c, 0xdf, 0xe0,
            0x6e, 0xaf, 0x70, 0xa0, 0xec, 0x0d, 0x71, 0x91,
        ];
        let ct = aes192_ecb_encrypt(&key, &pt).unwrap();
        assert_eq!(ct, expected_ct);
        let dec = aes192_ecb_decrypt(&key, &ct).unwrap();
        assert_eq!(dec, pt);

        // Full Spotifast inner credential blob round-trip (PBKDF2 + AES-192-ECB + XOR + varints)
        let cred = SpotifyCredential {
            username: "alice_spotify".into(),
            auth_type: 1,
            auth_data: b"reusable_grant_token_secret_bytes_999".to_vec(),
        };
        let device_id = "deadbeef0123456789abcdef0123456789abcdef";
        let inner_b64 = encrypt_inner_credential(&cred, device_id).unwrap();
        let recovered = decrypt_inner_credential(inner_b64.as_bytes(), device_id, "alice_spotify").unwrap();
        assert_eq!(recovered, cred);
        // Debug output must redact auth_data
        let dbg = format!("{:?}", recovered);
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("reusable_grant_token_secret_bytes_999"));
    }

    #[test]
    fn test_mdns_packet_build_parse_query_response_and_oom_rejection() {
        let cfg = ZeroconfConfig {
            device_id: "0123456789abcdef0123456789abcdef01234567".into(),
            remote_name: "SpotiRust TV".into(),
            port: 4070,
            cpath: "/zc".into(),
        };
        let ip = Ipv4Addr::new(192, 168, 1, 77);
        let wire = build_spotify_connect_announcement(&cfg, ip);
        let parsed = parse_mdns_packet(&wire).expect("parse mDNS packet");
        let discovered = extract_spotify_connect_service(&parsed).unwrap();
        assert_eq!(discovered.instance_name, "SpotiRust TV");
        assert_eq!(discovered.port, 4070);
        assert_eq!(discovered.cpath, "/zc");
        assert_eq!(discovered.address, Some(ip));

        // Build an mDNS PTR query for _spotify-connect._tcp.local.
        let mut query = Vec::new();
        query.extend_from_slice(&0u16.to_be_bytes());
        query.extend_from_slice(&0x0000u16.to_be_bytes()); // standard query
        query.extend_from_slice(&1u16.to_be_bytes()); // QD=1
        query.extend_from_slice(&0u16.to_be_bytes());
        query.extend_from_slice(&0u16.to_be_bytes());
        query.extend_from_slice(&0u16.to_be_bytes());
        encode_dns_name(&mut query, SERVICE_TYPE);
        query.extend_from_slice(&TYPE_PTR.to_be_bytes());
        query.extend_from_slice(&CLASS_IN.to_be_bytes());

        let broadcaster = MdnsBroadcaster::new(&cfg, ip);
        let resp = broadcaster
            .respond_to_query(&query)
            .expect("must respond to _spotify-connect._tcp.local. PTR query");
        let resp_parsed = parse_mdns_packet(&resp).unwrap();
        assert_eq!(resp_parsed.answers.len(), 4);

        // Untrusted mDNS packet claiming 65535 answers must be rejected without OOM
        let crafted_oom = [
            0x00, 0x00, 0x84, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00,
        ];
        assert!(parse_mdns_packet(&crafted_oom).is_err());
    }

    #[test]
    fn test_dh_peer_validation_and_live_localhost_add_user_with_callback() {
        let tv = DhKeyPair::from_private_bytes(vec![0x11; 32]);
        // Reject trivial/small-subgroup peer keys: 0, 1, P - 1, P
        assert!(tv.shared_secret(&[0]).is_err());
        assert!(tv.shared_secret(&[1]).is_err());
        let mut p_minus_one = DH_PRIME_BE;
        p_minus_one[95] -= 1;
        assert!(tv.shared_secret(&p_minus_one).is_err());
        assert!(tv.shared_secret(&DH_PRIME_BE).is_err());

        let cfg = ZeroconfConfig {
            device_id: "deadbeef0123456789abcdef0123456789abcdef".into(),
            remote_name: "SpotiRust TV".into(),
            port: 0,
            cpath: "/zc".into(),
        };
        let mut server = ZeroconfServer::start(
            cfg.clone(),
            Ipv4Addr::LOCALHOST,
            "spotirust-client-id".into(),
        )
        .expect("start localhost ZeroconfServer");
        let addr = server.local_addr();

        // Register a callback that queries server.active_user() (verifies lock is released before callback!)
        let cb_seen = Arc::new(Mutex::new(Vec::new()));
        let cb_seen_clone = Arc::clone(&cb_seen);
        let inner_ref = Arc::clone(&server.inner);
        server.set_event_callback(move |ev| {
            // Re-acquiring inner lock inside callback would deadlock if Mutex were still held!
            let _active = inner_ref.lock().unwrap().active_user.clone();
            cb_seen_clone.lock().unwrap().push(ev.clone());
        });

        let get_req = format!(
            "GET /zc?action=getInfo HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            addr
        );
        let (status, body) = http_exchange(addr, &get_req);
        assert_eq!(status, 200);
        let info = JsonValue::parse(&body).unwrap();
        let tv_pub = base64_decode(info.get("publicKey").and_then(JsonValue::as_str).unwrap()).unwrap();

        // Encrypt inner SpotifyCredential + outer Zeroconf envelope
        let cred = SpotifyCredential {
            username: "alice_spotify".into(),
            auth_type: 1,
            auth_data: b"secret_reusable_oauth_blob".to_vec(),
        };
        let inner_b64 = encrypt_inner_credential(&cred, &cfg.device_id).unwrap();
        let phone_dh = DhKeyPair::from_private_bytes(vec![0x5A; 32]);
        let shared = phone_dh.shared_secret(&tv_pub).unwrap();
        let outer_blob = encrypt_zeroconf_blob(&shared, &FIXED_IV, inner_b64.as_bytes());

        let form = format!(
            "action=addUser&userName={}&blob={}&clientKey={}&deviceName={}",
            url_encode("alice_spotify"),
            url_encode(&outer_blob),
            url_encode(&phone_dh.public_key_base64()),
            url_encode("Alice Pixel 9"),
        );
        let post_add = format!(
            "POST /zc HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            addr,
            form.len(),
            form
        );
        let (status, _) = http_exchange(addr, &post_add);
        assert_eq!(status, 200);

        let active = server.active_user().unwrap();
        assert_eq!(active.credential, cred);
        assert_eq!(cb_seen.lock().unwrap().len(), 1);

        // Oversized Content-Length > 16 KB must be rejected with 413
        let post_big = format!(
            "POST /zc HTTP/1.1\r\nHost: {}\r\nContent-Length: 999999\r\nConnection: close\r\n\r\n",
            addr
        );
        let (status_big, _) = http_exchange(addr, &post_big);
        assert_eq!(status_big, 413);

        // resetUsers
        let reset_form = "action=resetUsers";
        let post_reset = format!(
            "POST /zc HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            addr,
            reset_form.len(),
            reset_form
        );
        let (status, _) = http_exchange(addr, &post_reset);
        assert_eq!(status, 200);
        assert!(server.active_user().is_none());
        assert_eq!(cb_seen.lock().unwrap().len(), 2);

        server.stop();
    }

    #[test]
    fn test_inner_blob_short_16_bytes_and_zero_padding_compat() {
        // 1. Short credential fitting in a single 16-byte AES block must not underflow
        let short_cred = SpotifyCredential {
            username: "u".into(),
            auth_type: 1,
            auth_data: b"ab".to_vec(),
        };
        let device_id = "0123456789abcdef0123456789abcdef01234567";
        let enc = encrypt_inner_credential(&short_cred, device_id).unwrap();
        let dec = decrypt_inner_credential(enc.as_bytes(), device_id, "u").unwrap();
        assert_eq!(dec, short_cred);

        // 2. Real Spotify clients may zero-pad the final AES block (last byte == 0x00)
        let mut raw_blob = Vec::new();
        write_varint(&mut raw_blob, 0x49);
        write_varbytes(&mut raw_blob, b"real_user");
        write_varint(&mut raw_blob, 0x50);
        write_varint(&mut raw_blob, 1);
        write_varint(&mut raw_blob, 0x51);
        write_varbytes(&mut raw_blob, b"mobile_app_token_payload");
        while raw_blob.len() % 16 != 0 {
            raw_blob.push(0x00);
        }
        for i in 0x10..raw_blob.len() {
            raw_blob[i] ^= raw_blob[i - 0x10];
        }
        let key = derive_inner_blob_key(device_id, "real_user");
        let ct = aes192_ecb_encrypt(&key, &raw_blob).unwrap();
        let b64 = base64_encode(&ct);
        let parsed = decrypt_inner_credential(b64.as_bytes(), device_id, "real_user").unwrap();
        assert_eq!(parsed.username, "real_user");
        assert_eq!(parsed.auth_type, 1);
        assert_eq!(parsed.auth_data, b"mobile_app_token_payload");
    }

    #[test]
    fn test_decrypt_inner_credential_with_binary_non_utf8_first_field() {
        // Real official Spotify clients put arbitrary tag + binary (non-UTF-8) first field
        let device_id = "0123456789abcdef0123456789abcdef01234567";
        let mut raw_blob = Vec::new();
        raw_blob.push(0x99); // non-0x49 tag byte (>= 0x80)
        write_varbytes(&mut raw_blob, &[0xFF, 0xFE, 0x80, 0xC0, 0x01, 0x02]); // non-UTF-8
        raw_blob.push(0x50);
        write_varint(&mut raw_blob, 1);
        raw_blob.push(0x51);
        write_varbytes(&mut raw_blob, b"official_client_reusable_cred");
        while raw_blob.len() % 16 != 0 {
            raw_blob.push(0x00);
        }
        for i in 0x10..raw_blob.len() {
            raw_blob[i] ^= raw_blob[i - 0x10];
        }
        let key = derive_inner_blob_key(device_id, "spotify_mobile_user");
        let ct = aes192_ecb_encrypt(&key, &raw_blob).unwrap();
        let b64 = base64_encode(&ct);

        let parsed = decrypt_inner_credential(b64.as_bytes(), device_id, "spotify_mobile_user")
            .expect("must accept binary non-UTF-8 first field like librespot");
        assert_eq!(parsed.username, "spotify_mobile_user");
        assert_eq!(parsed.auth_type, 1);
        assert_eq!(parsed.auth_data, b"official_client_reusable_cred");
    }

    #[test]
    fn test_dh_to_be_bytes_strips_leading_zeros_and_chunked_and_error_mac_and_mdns_qu() {
        // 1. BigUint::to_be_bytes() strips leading zero bytes
        let small = BigUint::from_be_bytes(&[0x00, 0x00, 0x01, 0x23]);
        assert_eq!(small.to_be_bytes(), vec![0x01, 0x23]);
        assert_eq!(BigUint::zero().to_be_bytes(), vec![0x00]);

        // 2. Live ZeroconfServer: chunked POST addUser + ERROR-MAC response
        let cfg = ZeroconfConfig {
            device_id: "deadbeef0123456789abcdef0123456789abcdef".into(),
            remote_name: "SpotiRust TV".into(),
            port: 0,
            cpath: "/zc".into(),
        };
        let mut server = ZeroconfServer::start(
            cfg.clone(),
            Ipv4Addr::LOCALHOST,
            "spotirust-client-id".into(),
        )
        .unwrap();
        let addr = server.local_addr();
        let tv_pub = base64_decode(&server.public_key_base64()).unwrap();
        let phone_dh = DhKeyPair::from_private_bytes(vec![0x5A; 32]);
        let shared = phone_dh.shared_secret(&tv_pub).unwrap();

        // 2a. Tampered MAC returns HTTP 200 OK with status=102, spotifyError=1, ERROR-MAC
        let bad_blob = base64_encode(&[0x42u8; 48]);
        let bad_form = format!(
            "action=addUser&userName=alice&blob={}&clientKey={}",
            url_encode(&bad_blob),
            url_encode(&phone_dh.public_key_base64()),
        );
        let post_bad = format!(
            "POST /zc HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            addr, bad_form.len(), bad_form
        );
        let (st, body) = http_exchange(addr, &post_bad);
        assert_eq!(st, 200);
        let j = JsonValue::parse(&body).unwrap();
        assert_eq!(j.get("status").and_then(JsonValue::as_u64), Some(102));
        assert_eq!(j.get("spotifyError").and_then(JsonValue::as_u64), Some(1));
        assert_eq!(j.get("statusString").and_then(JsonValue::as_str), Some("ERROR-MAC"));

        // 2b. Transfer-Encoding: chunked POST addUser
        let cred = SpotifyCredential {
            username: "chunked_user".into(),
            auth_type: 1,
            auth_data: b"chunked_token".to_vec(),
        };
        let inner_b64 = encrypt_inner_credential(&cred, &cfg.device_id).unwrap();
        let outer_blob = encrypt_zeroconf_blob(&shared, &FIXED_IV, inner_b64.as_bytes());
        let form = format!(
            "action=addUser&userName=chunked_user&blob={}&clientKey={}",
            url_encode(&outer_blob),
            url_encode(&phone_dh.public_key_base64()),
        );
        let mid = form.len() / 2;
        let chunked_body = format!(
            "{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            mid, &form[..mid], form.len() - mid, &form[mid..]
        );
        let post_chunked = format!(
            "POST /zc HTTP/1.1\r\nHost: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{}",
            addr, chunked_body
        );
        let (st_c, _) = http_exchange(addr, &post_chunked);
        assert_eq!(st_c, 200);
        assert_eq!(server.active_user().unwrap().credential, cred);
        server.stop();

        // 3. mDNS QU bit and legacy unicast handling
        let ip = Ipv4Addr::new(192, 168, 1, 77);
        let build_q = |id: u16, qclass: u16| -> Vec<u8> {
            let mut q = Vec::new();
            q.extend_from_slice(&id.to_be_bytes());
            q.extend_from_slice(&0u16.to_be_bytes());
            q.extend_from_slice(&1u16.to_be_bytes());
            q.extend_from_slice(&0u16.to_be_bytes());
            q.extend_from_slice(&0u16.to_be_bytes());
            q.extend_from_slice(&0u16.to_be_bytes());
            encode_dns_name(&mut q, SERVICE_TYPE);
            q.extend_from_slice(&TYPE_PTR.to_be_bytes());
            q.extend_from_slice(&qclass.to_be_bytes());
            q
        };

        // QU bit set (0x8001) -> preserved in parse_mdns_packet and unicast reply with id
        let q_qu = build_q(0x1234, 0x8001);
        let parsed_qu = parse_mdns_packet(&q_qu).unwrap();
        assert!(parsed_qu.questions[0].wants_unicast());
        let peer_5353 = SocketAddr::from((Ipv4Addr::new(192, 168, 1, 50), 5353));
        let (resp_qu, target_qu) = respond_to_mdns_query_for_peer(&q_qu, &cfg, ip, peer_5353).unwrap();
        assert_eq!(target_qu, peer_5353);
        assert_eq!(parse_mdns_packet(&resp_qu).unwrap().id, 0x1234);

        // Legacy unicast (src port != 5353, QM query) -> unicast reply with original id, ttl=10, no cache-flush
        let q_legacy = build_q(0xABCD, CLASS_IN);
        let peer_ephemeral = SocketAddr::from((Ipv4Addr::new(192, 168, 1, 51), 54321));
        let (resp_leg, target_leg) = respond_to_mdns_query_for_peer(&q_legacy, &cfg, ip, peer_ephemeral).unwrap();
        assert_eq!(target_leg, peer_ephemeral);
        let parsed_leg = parse_mdns_packet(&resp_leg).unwrap();
        assert_eq!(parsed_leg.id, 0xABCD);
        for rec in &parsed_leg.answers {
            let ttl = match rec {
                MdnsRecord::Ptr { ttl, .. }
                | MdnsRecord::Srv { ttl, .. }
                | MdnsRecord::Txt { ttl, .. }
                | MdnsRecord::A { ttl, .. }
                | MdnsRecord::Other { ttl, .. } => *ttl,
            };
            assert_eq!(ttl, 10);
        }
        // Verify cache-flush bit (0x8001) does not appear in legacy unicast response
        assert!(!resp_leg.windows(2).any(|w| w == [0x80, 0x01]));

        // Standard multicast query (port 5353, QM) -> multicast reply with id = 0
        let (resp_mc, target_mc) = respond_to_mdns_query_for_peer(&q_legacy, &cfg, ip, peer_5353).unwrap();
        assert_eq!(target_mc, SocketAddr::from((MDNS_MULTICAST_ADDR, MDNS_PORT)));
        assert_eq!(parse_mdns_packet(&resp_mc).unwrap().id, 0);
    }
}
