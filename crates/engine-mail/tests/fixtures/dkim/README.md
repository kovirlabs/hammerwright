# DKIM test fixtures

Test keys only: made once with `openssl` for the tests and public from the
first commit. Never use them to sign real mail.

- `test-key-pkcs8.pem`, `test-key-pkcs1.pem`: one RSA 2048 key in both
  formats; `test-key-public.pem` is its public half as `openssl` writes it.
- `test-key-ec.pem`: a P-256 key, for the refusal of other key types.
- `rfc8463-rsa-1024.pem`, `rfc8463-message.eml`: the RSA key and the signed
  message (relaxed/relaxed) of RFC 8463, appendix A. CRLF line endings.
