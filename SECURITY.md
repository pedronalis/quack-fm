# Security

Please don't open a public issue for a security problem. Use [Report a vulnerability](https://github.com/pedronalis/quack-fm/security/advisories/new) instead: only you and I can see it.

Tell me the version (`quack --version`), what an attacker could do and how to reproduce it. A sample file helps, if there is one.

Only the latest release gets fixes. I maintain Quack by myself, so an answer can take a few days.

Where a problem is most likely:

- previews and thumbnails, which read files you may not trust. A separate process does it, and it shouldn't reach your other files or the network
- video and audio playback, which still happens inside the app
- Git status, which runs `git` in folders you may not trust
- archives, when extracting could write outside the chosen folder
- custom actions, which run a program with the names of your files as arguments
- the D-Bus services that open folders and answer Open and Save dialogs

Em português, pode escrever no mesmo lugar.
