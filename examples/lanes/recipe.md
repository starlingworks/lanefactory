# Recipe

An example for `migrate.py`: write down here how one place is changed.

1. Replace every call of `old_send(message)` in the named file by `send(message)`.
2. `send` raises an error where `old_send` returned `False`: turn a check of the result into error handling.
3. Leave the definition of `old_send` alone. A file that only defines it needs no change.

Change nothing else in the file.
