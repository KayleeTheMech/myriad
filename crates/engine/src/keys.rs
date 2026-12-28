//! Federation signature headers (D0011). Key files, encoding, signatures and
//! nonces are `common::signing`'s.

#[cfg(test)]
pub use common::signing::{KEY_HEADER, SIGNATURE_HEADER};
pub use common::signing::{request_headers as sign, signed_by};

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue};
    use ed25519_dalek::SigningKey;

    use common::signing;

    use super::*;

    fn headers(pairs: &[(&'static str, String)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn signature_covers_exact_body_and_key() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let body = br#"{"query":"x"}"#;
        let signed = sign(&key, body);
        assert_eq!(
            signed_by(&headers(&signed), body),
            Some(key.verifying_key())
        );
        assert_eq!(signed_by(&headers(&signed), br#"{"query":"y"}"#), None);
        assert_eq!(signed_by(&headers(&signed[..1]), body), None);

        let other = SigningKey::from_bytes(&[8; 32]);
        let swapped = [
            (KEY_HEADER, signing::encode_key(&other.verifying_key())),
            signed[1].clone(),
        ];
        assert_eq!(signed_by(&headers(&swapped), body), None);
    }

    #[test]
    fn wire_encoding_is_unpadded_base64url() {
        let key = SigningKey::from_bytes(&[9; 32]);
        let [(_, public), (_, signature), _] = sign(&key, b"body");
        assert_eq!(public.len(), 43);
        assert_eq!(signature.len(), 86);
        assert!(!public.contains('=') && !signature.contains('='));
        assert_eq!(signing::decode_key(&public), Some(key.verifying_key()));
    }
}
