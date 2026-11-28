---
cargo/devlanes: patch
cargo/devlanes-config: patch
---

Changed the user config check to leave out only a bad list item, such as one entry of `tls.trust`, where its whole section used to fall back to defaults.
