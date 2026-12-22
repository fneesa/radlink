# What the voice server stores

For whoever runs the server, to inform the people who use it. This is a description of the software, not legal advice; check the rules that apply to you, including the licence for your radio frequencies if radios are connected.

| What | Where | How long |
|---|---|---|
| Names of devices and groups, which device belongs to which group | `data/state.json` | Until an administrator removes them |
| Who spoke when, for how long, in which group, and why it ended | `data/audit.jsonl` | The log has a limited size (11 files of 10 MiB); the oldest entries are deleted |
| Devices added, removed and joined, and who did it | `data/audit.jsonl` | The same |
| Addresses that sent wrong join codes | Memory | Until a restart |
| When a device was last connected | Memory | Until a restart |

**No voice is stored.** It is encrypted between each device and the server, and decrypted in the server so that it can be passed on. There is no end-to-end encryption, because a radio gateway has to hear the voice.

If a radio on a gateway is in a group, the group hears everybody who talks on that radio channel, also people who do not know the group. Tell them. The log then shows the name of the radio, not of the person; the audit log of the gateway names who made the radio transmit.

A device name can identify a person. Name devices after posts or vehicles if that is enough.

An administrator sees who is online and who is speaking, and cannot listen on the admin page.

**On the phone,** the app stores the server, the name of the device, its token (encrypted with a key that does not leave the phone; Android 5 does not offer that) and its settings. It uses the microphone only while the device has the permission to speak. Once a day, when it is opened, it asks GitHub for the newest version; GitHub sees the address of the phone.
