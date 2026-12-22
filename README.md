# Starling Simple Voice Port

An unofficial voice chat client for [Starling](https://github.com/JuanLuci/starling), the Minecraft launcher for Android. You talk to players near you on servers that run [Simple Voice Chat](https://github.com/henkelmax/simple-voice-chat).

It isn't made, checked or supported by the author of Simple Voice Chat. Please don't send them bug reports about it.

## What it does

- Works with Simple Voice Chat servers 2.4, 2.5, 2.6 and 2.7. It picks the right version by itself.
- Push to talk with a button on the screen, or voice activation.
- A menu button on the screen. You can move and resize both buttons.
- Groups, with or without a password, and group invites.
- Volume for each player and for each kind of server sound.
- Noise suppression, automatic microphone gain and 3D sound.
- Recording to MP3, when the server allows it.

## Install

You need Starling 0.9.3 (Minecraft 26.3).

1. Download `voicechat_client.smod` from the [latest release](../../releases/latest). If your phone saves it as a `.zip`, rename it so it ends in `.smod`.
2. In Starling, open **Mods** and import the file.
3. Turn the mod on, press **Compile** and wait a few minutes.
4. Restart the game, join a server with voice chat, and allow the microphone.

## Good to know

- There is no invite button yet. Type `/voicechat invite NAME` in the chat instead.
- If nobody hears you, check that Starling is allowed to use the microphone.

## Build the .smod yourself

You need Python. This packs the source; Starling compiles it when you press Compile.

```
python -I tools/pack.py client dist/voicechat_client.smod
```

| Folder | What is in it |
|---|---|
| `client` | The mod |
| `client/vendor` | Libraries that Starling's build service doesn't have |
| `libtest` | A small test mod: checks the libraries, microphone and speaker on a phone |
| `tools` | Scripts that pack and check the mod |

## Licenses

- Simple Voice Chat is "All Rights Reserved" by Max Henkel. This project is a separate program written in Rust that speaks the same network protocol, with its own code and pictures. Setting names, translation keys and many short button labels are the same.
- The libraries in `client/vendor` and `libtest/vendor` keep their own licenses, found in their folders.
- The MP3 code in `client/src/mp3` is based on rusty_mp3 (Apache 2.0, see `client/src/mp3/license.rs`).
- The automatic gain control is a port of SpeexDSP's (BSD, see [SPEEXDSP-LICENSE.txt](SPEEXDSP-LICENSE.txt)).
- No license has been chosen for the rest of the code yet.
