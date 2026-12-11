# Task — fix wrapped-wake detection, started_seq, and root ancestors

Realizes `kino://0fd8dc8692b2bd6f9280e52d894fa40933b87eeed4b4c6c5de88f7b80764bd18`
and `kino://a928b72d7104fd45b5a63f27febfa3b0b5b5e3630473b833bca59eecb6e9c9ef`.
Addresses puppet prompt #2 (review-3); wire format unchanged.

## Done when

- `classify_notify` matches real `<task-notification>…Stop hook…` wrapped wakes
  as well as bare `PUPPET` prompts, without matching pasted logs.
- `started_seq` is tracked separately from the model's `seq` done marker, and
  `waiting` uses `max(seq, started_seq)`.
- `validate_policy_root` refuses roots equal to, under, or an ancestor of
  sensitive credential paths (including `~/.config` and non-standard `HOME`
  ancestors).
- Tests first; full workspace tests, clippy, and rustfmt clean; pushed.

## Plan

kino://20c6df19297e551c4417af5dfcc11e0198437ae99a6a9f187daa937ca46f1164
