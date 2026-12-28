# Security Policy

## Supported Versions

Security fixes are provided for the **latest 2.x release** of **FSR4Injector-Deck** (`XenoSlug/FSR4Injector-Deck`).

| Version | Supported |
|---|---|
| Latest `2.x` | Yes |
| Older `2.x` / `1.x` | No |

## Reporting a Vulnerability

Please **do not** report security vulnerabilities in a public issue.

Instead, use GitHub's **Private Vulnerability Reporting**:
1. Open the repository on GitHub: `https://github.com/XenoSlug/FSR4Injector-Deck`
2. Go to **Security → Report a vulnerability**.
3. Include affected version, Steam Deck / SteamOS / Proton details, reproduction steps, and impact if known.

*(If Private Vulnerability Reporting is temporarily unavailable in repository settings, enable it under **Settings → Code security → Private vulnerability reporting**.)*

## Scope

**In scope:**
- Plugin frontend and Quick Access Menu code (`src/`)
- Rust backend (`backend/`)
- Packaging, build scripts, and GitHub Actions workflows (`scripts/`, `.github/workflows/`)
- The bundled LGPL-2.1+ `amdxc64.dll` shim (`shim/`, `bin/amdxc64.dll`)

**Out of scope (third-party upstream binaries):**
- Downloaded **Official AMD Lite** library (`amdxcffx64.dll`), governed by AMD's Software EULA and upstream AMD releases
- Downloaded **Cyboman RDNA 2** builds (`zgauthier2000/fsr4-shader-performance-overrides`), governed by that upstream project and its GPL-2.0 license

This fork is a modified Steam Deck Edition of `Rayekkk/FSR4Injector` and is not maintained or supported by Rayek.
