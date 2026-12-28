// A manual check in a real browser: tagger.js must build the same tag bytes and Ed25519
// signatures as `Tag::signed_bytes` and `common::signing`, whose test reads the same file.

import { signedBytes, signTag, unsupported } from '/static/js/tagger.js';

// RFC 8410 PKCS8 wrapping of a 32-byte Ed25519 seed.
const PKCS8_PREFIX = [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];

const summary = document.querySelector('#summary');
const results = document.querySelector('#results');

async function check() {
  const problem = await unsupported();
  if (problem) {
    summary.textContent = `Not checked: ${problem}`;
    summary.classList.add('is-warning');
    return;
  }
  const vectors = await (await fetch('/static/tag-vectors.json')).json();
  const pkcs8 = new Uint8Array([...PKCS8_PREFIX, ...fromHex(vectors.seed_hex)]);
  const key = await crypto.subtle.importKey('pkcs8', pkcs8, 'Ed25519', true, ['sign']);
  const publicKey = (await crypto.subtle.exportKey('jwk', key)).x;
  let passed = report('public key from the seed', [['key', publicKey === vectors.public_key]]);
  const decoder = new TextDecoder();
  for (const tag of vectors.tags) {
    const bytes = decoder.decode(signedBytes(tag)) === tag.signed_bytes;
    const signature = (await signTag(key, tag)) === tag.signature;
    passed = report(`${tag.id} on ${tag.filter}, ${tag.direction}, day ${tag.day}`,
      [['bytes', bytes], ['signature', signature]]) && passed;
  }
  summary.textContent = passed ? `All ${vectors.tags.length} vectors pass.` : 'Some vectors fail.';
  summary.classList.add(passed ? 'is-success' : 'is-danger');
}

function report(name, checks) {
  const item = document.createElement('li');
  for (const [label, passed] of checks) {
    const badge = document.createElement('span');
    badge.className = passed ? 'tag is-success' : 'tag is-danger';
    badge.textContent = `${label}: ${passed ? 'pass' : 'fail'}`;
    item.append(badge, ' ');
  }
  item.append(name);
  results.append(item);
  return checks.every(([, passed]) => passed);
}

function fromHex(hex) {
  return Uint8Array.from(hex.match(/../g), (pair) => parseInt(pair, 16));
}

check().catch((error) => {
  summary.textContent = `The check failed: ${error.message || error}`;
  summary.classList.add('is-danger');
});
