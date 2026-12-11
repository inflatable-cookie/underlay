// Inspect the non-secret Effigy config layers without printing their values.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

const root = process.argv[2];
const merged = {};
try {
  for (const name of ["default.toml", "effigy.toml", "local.toml"]) {
    const file = join(root, "config", name);
    if (!existsSync(file)) {
      if (name === "local.toml") continue;
      throw new Error(`config/${name} is missing`);
    }
    let layer;
    try {
      layer = Bun.TOML.parse(readFileSync(file, "utf8"));
    } catch {
      throw new Error(`cannot parse config/${name}`);
    }
    merge(merged, layer);
  }
  const legacy = Boolean(merged.public_api || merged.acme_api?.runtime);
  const required = legacy
    ? ["acme_api.runtime.host", "acme_api.runtime.port", "acme_api.cors.allowed_origins", "acme_api.cors.cookie_same_site_strict", "acme_api.auth.webauthn_rp_id", "acme_api.auth.webauthn_rp_origin", "acme_api.auth.webauthn_rp_name", "public_api.base_url", "public_api.admin_url", "public_api.front_url"]
    : ["server.host", "server.port", "web.cors.allowed_origins", "web.cookies.same_site", "auth.webauthn_rp_id", "auth.webauthn_rp_origins", "app.urls.api_base_url", "app.urls.admin_url", "app.urls.front_url"];
  const missing = required.filter((key) => {
    const value = key.split(".").reduce((obj, part) => obj?.[part], merged);
    return value == null || value === "" || (Array.isArray(value) && value.length === 0);
  });
  if (!legacy && !merged.auth?.webauthn_rp_name && !merged.app?.name) missing.push("auth.webauthn_rp_name (or app.name)");
  if (missing.length) throw new Error(`missing config keys: ${missing.join(", ")}`);
  console.log(`Config sections present: ${legacy ? "acme_api runtime/cors/auth, public_api" : "server, web.cors, web.cookies, auth, app.urls"} (default + effigy + optional local overlay)`);
} catch (error) {
  console.error(`Config check failed: ${error.message}`);
  process.exitCode = 1;
}

function merge(target, source) {
  for (const [key, value] of Object.entries(source)) {
    if (value && typeof value === "object" && !Array.isArray(value)) {
      if (!target[key] || typeof target[key] !== "object" || Array.isArray(target[key])) target[key] = {};
      merge(target[key], value);
    } else target[key] = value;
  }
}
