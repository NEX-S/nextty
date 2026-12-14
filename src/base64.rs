//! RFC 4648 Base64 for OSC 52 clipboard text.

use base64::{
    Engine, alphabet, encoded_len,
    engine::general_purpose::{GeneralPurpose, PAD_INDIFFERENT},
};

const OSC52: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    PAD_INDIFFERENT.with_decode_allow_trailing_bits(true),
);

/// Padding is optional; bits after the last whole byte are ignored.
pub(crate) fn decode_utf8(input: &[u8]) -> Option<String> {
    String::from_utf8(OSC52.decode(input).ok()?).ok()
}

pub(crate) fn encode(bytes: &[u8], output: &mut Vec<u8>) {
    let start = output.len();
    output.resize(start + encoded_len(bytes.len(), true).unwrap(), 0);
    OSC52.encode_slice(bytes, &mut output[start..]).unwrap();
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc_vectors_and_unicode() {
        for (encoded, plain) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v", "foo"),
            ("Zm9vYg==", "foob"),
            ("Zm9vYmE=", "fooba"),
            ("Zm9vYmFy", "foobar"),
            ("5Lit5paH", "中文"),
        ] {
            assert_eq!(
                super::decode_utf8(encoded.as_bytes()).as_deref(),
                Some(plain)
            );
            let mut output = Vec::new();
            super::encode(plain.as_bytes(), &mut output);
            assert_eq!(output, encoded.as_bytes());
        }
        assert_eq!(super::decode_utf8(b"Zh").as_deref(), Some("f"));
        assert_eq!(super::decode_utf8(b"Z"), None);
        assert_eq!(super::decode_utf8(b"/w=="), None);
    }
}
