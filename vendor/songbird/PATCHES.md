Songbird 0.6.1 from crates.io, upstream commit 957e17fcbc687cd88979c90b76bdf79017803b09, ISC license.

This local patch updates ringbuf to 0.5.3 and davey to 0.3.0. The voice gateway uses DaveSession's transition API, passes recognized users to process_welcome, and skips ignored commits. Removed one unused import. Remove the workspace patch once an upstream release supports these dependency versions.
