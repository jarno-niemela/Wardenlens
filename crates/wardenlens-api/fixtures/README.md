# Synthetic login fixtures

`synthetic-user.password` is the documented password of the synthetic user the browser tests of
`wardenlens-e2e` log in as (ADR 0011 section 4). It is a credential for nothing: it opens no real
account, and nobody should reuse it.

`synthetic-user.phc` is that password hashed by `hash_new_password` at `Cost::CURRENT` (the Argon2id
cost of ADR 0009 section 2.4). It is committed so a browser test never hashes at run time and the string
can be reviewed. Both files are read with exactly one trailing line ending removed (`\n` or `\r\n`);
nothing else is trimmed.

Two ordinary unit tests in `src/password/tests.rs` guard them in the gate: the string's algorithm and
`m`, `t`, `p` equal `Cost::CURRENT`, and `verify_stored` accepts the password against the string and
rejects a different one.

## Regenerating the string

Needed after a `Cost::CURRENT` change (the first test fails and prints this command) or a password
change (the second does). Run by a maintainer, not by the gate:

```sh
cargo test -p wardenlens-api --locked -- --ignored --nocapture prints_synthetic_phc
```

Put the printed `$argon2id$...` line in `synthetic-user.phc` and commit it. The salt is fresh each time,
so the file changes on every regeneration.
