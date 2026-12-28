// "Index your webpage": solves the signed challenge in a Web Worker, so the page stays usable.
// Finds a nonce such that SHA-256(challenge + nonce) has at least `bits` leading zero bits; the
// server checks the same. SHA-256 is written out here because crypto.subtle needs HTTPS and is
// slow per call. This one file is both the page script and the worker (the CSP allows workers
// from 'self' only). Without JavaScript the form stays disabled and says so.
"use strict";

const K = new Int32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);
const INITIAL = [
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];
const W = new Int32Array(64);

// Adds the 64-byte block of `bytes` at `at` to the state `h`.
function compress(h, bytes, at) {
  for (let i = 0; i < 16; i++) {
    const j = at + i * 4;
    W[i] = (bytes[j] << 24) | (bytes[j + 1] << 16) | (bytes[j + 2] << 8) | bytes[j + 3];
  }
  for (let i = 16; i < 64; i++) {
    const a = W[i - 15];
    const b = W[i - 2];
    const s0 = ((a >>> 7) | (a << 25)) ^ ((a >>> 18) | (a << 14)) ^ (a >>> 3);
    const s1 = ((b >>> 17) | (b << 15)) ^ ((b >>> 19) | (b << 13)) ^ (b >>> 10);
    W[i] = (W[i - 16] + s0 + W[i - 7] + s1) | 0;
  }
  let a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7];
  for (let i = 0; i < 64; i++) {
    const s1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
    const t1 = (hh + s1 + ((e & f) ^ (~e & g)) + K[i] + W[i]) | 0;
    const s0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
    const t2 = (s0 + ((a & b) ^ (a & c) ^ (b & c))) | 0;
    hh = g; g = f; f = e; e = (d + t1) | 0; d = c; c = b; b = a; a = (t1 + t2) | 0;
  }
  h[0] = (h[0] + a) | 0; h[1] = (h[1] + b) | 0; h[2] = (h[2] + c) | 0; h[3] = (h[3] + d) | 0;
  h[4] = (h[4] + e) | 0; h[5] = (h[5] + f) | 0; h[6] = (h[6] + g) | 0; h[7] = (h[7] + hh) | 0;
}

// Leading zero bits of the digest in `h`.
function zeroBits(h) {
  for (let i = 0; i < 8; i++) {
    if (h[i] !== 0) return i * 32 + Math.clz32(h[i]);
  }
  return 256;
}

// The smallest counter whose decimal text, appended to `challenge` (ASCII), gives a digest with
// `bits` leading zero bits. The challenge's full blocks are hashed once.
function solve(challenge, bits, progress) {
  const prefix = new Uint8Array(challenge.length);
  for (let i = 0; i < prefix.length; i++) prefix[i] = challenge.charCodeAt(i);
  const mid = Int32Array.from(INITIAL);
  const full = prefix.length - (prefix.length % 64);
  for (let at = 0; at < full; at += 64) compress(mid, prefix, at);
  const rest = prefix.length - full;
  const state = new Int32Array(8);
  const tail = new Uint8Array(192);
  tail.set(prefix.subarray(full), 0);
  const view = new DataView(tail.buffer);
  const started = performance.now();
  for (let nonce = 0; ; nonce++) {
    const digits = String(nonce);
    const used = rest + digits.length;
    const blocks = used + 9 <= 64 ? 1 : 2;
    for (let i = 0; i < digits.length; i++) tail[rest + i] = digits.charCodeAt(i);
    tail[used] = 0x80;
    tail.fill(0, used + 1, blocks * 64);
    // Message length in bits: below 2^32 here, so the high word stays zero.
    view.setUint32(blocks * 64 - 4, (prefix.length + digits.length) * 8);
    state.set(mid);
    for (let b = 0; b < blocks; b++) compress(state, tail, b * 64);
    if (zeroBits(state) >= bits) return String(nonce);
    // Every 2^17 attempts, tell the page how far the search is and how long it took.
    if (nonce % 131072 === 131071) progress(nonce + 1, performance.now() - started);
  }
}

if (typeof document === "undefined") {
  // Worker side: progress messages carry `tried` and `ms` since the start, the answer `nonce`.
  self.onmessage = (event) => {
    const { challenge, bits } = event.data;
    const nonce = solve(challenge, bits, (tried, ms) => self.postMessage({ tried, ms }));
    self.postMessage({ nonce });
  };
} else {
  const form = document.getElementById("submit-form");
  if (form) {
    const status = document.getElementById("submit-status");
    const button = document.getElementById("submit-button");
    const nonce = document.getElementById("submit-nonce");
    const challenge = form.dataset.challenge;
    // The difficulty is the challenge's third field.
    const bits = parseInt(challenge.split(".")[2], 10);
    // Expected attempts are 2^bits. The wait comes from the rate the worker measures on its
    // first batches, so nothing is promised before there is a rate.
    const expected = 2 ** bits;
    const intro = `Solving the puzzle (difficulty ${bits})`;
    status.textContent = `${intro}...`;
    try {
      const worker = new Worker("/static/js/submit.js");
      worker.onmessage = (event) => {
        if (event.data.tried !== undefined) {
          const { tried, ms } = event.data;
          const seconds = ms / 1000;
          const count = `${tried.toLocaleString()} attempts tried`;
          if (tried > expected) {
            // Past the average: a percentage would pass 100, so show the work done.
            status.textContent = `${intro}: ${count} in ${Math.round(seconds)} s, longer than average.`;
          } else {
            const wait = Math.round(expected / (tried / seconds));
            const about = wait < 1 ? "under 1 s" : `about ${wait} s`;
            const share = Math.round((tried / expected) * 100);
            status.textContent = `${intro}, ${about} expected: ${count}, ${share}% of the expected number.`;
          }
          return;
        }
        nonce.value = event.data.nonce;
        button.disabled = false;
        status.textContent = "Ready to submit.";
        worker.terminate();
      };
      worker.onerror = () => {
        status.textContent = "The puzzle could not be solved in this browser.";
      };
      worker.postMessage({ challenge, bits });
    } catch (err) {
      status.textContent = "This browser cannot run the puzzle (web workers are needed).";
    }
  }
}
