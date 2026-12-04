// Passkeys on the engine's pages. A form with `data-passkey` (`login`,
// `register` or `setup`) asks the server for options, runs the browser's
// passkey dialog, puts the answer in its hidden `credential` field and
// submits. Everything else is plain HTML; without WebAuthn the form hides
// and the `data-passkey-unsupported` note shows.
const b64 = (buf) =>
  btoa(String.fromCharCode(...new Uint8Array(buf)))
    .replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const bin = (s) =>
  Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));

for (const form of document.querySelectorAll("form[data-passkey]")) {
  if (!window.PublicKeyCredential || !navigator.credentials) {
    form.hidden = true;
    document.querySelector("[data-passkey-unsupported]")?.removeAttribute("hidden");
    continue;
  }
  form.addEventListener("submit", async (ev) => {
    if (form.elements.credential.value) return;
    ev.preventDefault();
    const button = form.querySelector("button");
    const status = form.querySelector("[data-passkey-status]");
    button.disabled = true;
    try {
      const purpose = form.dataset.passkey;
      const body = new URLSearchParams({
        _csrf: form.elements._csrf.value,
        purpose,
        token: form.elements.token?.value ?? "",
      });
      const r = await fetch("/account/passkey/options/", { method: "POST", body });
      if (!r.ok) throw new Error(`options: ${r.status}`);
      const pk = (await r.json()).publicKey;
      pk.challenge = bin(pk.challenge);
      let cred;
      if (purpose === "login") {
        cred = await navigator.credentials.get({ publicKey: pk });
      } else {
        pk.user.id = bin(pk.user.id);
        pk.excludeCredentials = pk.excludeCredentials.map((c) => ({ ...c, id: bin(c.id) }));
        cred = await navigator.credentials.create({ publicKey: pk });
      }
      const res = cred.response;
      const out = { id: cred.id, type: cred.type, response: { clientDataJSON: b64(res.clientDataJSON) } };
      if (res.attestationObject) out.response.attestationObject = b64(res.attestationObject);
      if (res.authenticatorData) {
        out.response.authenticatorData = b64(res.authenticatorData);
        out.response.signature = b64(res.signature);
        if (res.userHandle) out.response.userHandle = b64(res.userHandle);
      }
      form.elements.credential.value = JSON.stringify(out);
      form.submit();
    } catch (e) {
      console.warn("passkey:", e);
      if (status) status.hidden = false;
      button.disabled = false;
    }
  });
}
