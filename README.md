<p align="center"><img src="client/page/banner.png" alt="Simple Voice Port: talk to players near you in Starling"></p>

# Starling Simple Voice Port

An unofficial voice chat client for [Starling](https://github.com/JuanLuci/starling), the Minecraft launcher for Android. You talk to players near you on servers that run [Simple Voice Chat](https://github.com/henkelmax/simple-voice-chat).

It isn't made, checked or supported by the author of Simple Voice Chat. Please don't send them bug reports about it.

<p align="center"><img src="docs/game.png" width="800" alt="In the game: holding the green talk button while standing next to another player"></p>

## What it does

- Works with Simple Voice Chat servers 2.4, 2.5, 2.6 and 2.7. It picks the right version by itself.
- Push to talk with a button on the screen, or voice activation.
- Groups, with or without a password, and group invites.
- Volume for each player and for each kind of server sound.
- Noise suppression, automatic microphone gain and 3D sound.
- Recording to MP3, when the server allows it.

## Buttons on the screen

![The talk button and the menu button, normal and pressed](docs/buttons.png)

Hold the microphone button to talk. It turns green while you talk and gets a red line when you are muted. The speaker button opens the voice menu.

You can move both buttons, change their size or hide them, in **Settings > Screen Buttons**:

<p align="center"><img src="docs/button-editor.png" width="700" alt="The button editor: tap where the button should go, and change its size"></p>

## The voice menu

<img src="docs/menu.png" width="420" alt="The voice menu">

| Button | What it does |
|---|---|
| Microphone | Mutes or unmutes you |
| Speaker | Turns all voice chat sound off or on |
| Sliders | Opens the volume of each player and server sound |
| Red dot | Starts or stops a recording, when the server allows it |
| Eye | Shows or hides the voice chat icons |
| Red X | Closes the menu |

## Settings

<img src="docs/settings.png" width="480" alt="The settings page">

| Setting | What it does |
|---|---|
| Voice Chat Volume | How loud everyone is |
| Gain | Makes your microphone louder or quieter, by itself or by hand |
| Noise Suppression | Removes background noise from your microphone |
| Activation Method | Push to talk, or talk whenever the microphone hears you |
| Crossed-out microphone and green bar | Tests your microphone: you hear yourself and see how loud you are |
| 3D Audio | Lets you hear which side a voice comes from |
| Select Microphone, Select Speaker | Which microphone and speaker to use |
| Screen Buttons | Moves, resizes or hides the buttons on the screen |
| Icons | Switches between the new and the old icons |

## Groups and volumes

People in the same group hear each other from anywhere. A lock means the group has a password.

| Group list | New group | Volume of each player |
|---|---|---|
| <img src="docs/groups.png" width="260" alt="The group list"> | <img src="docs/create-group.png" width="260" alt="Making a group with a password"> | <img src="docs/volumes.png" width="260" alt="The volume of each player"> |

## Icons

![The new icons](docs/icons-new.png)

Do you like the older look more? Change **Icons** to Old in the settings:

![The old icons](docs/icons-old.png)

## Install

You need Starling 0.9.3 (Minecraft 26.3).

1. Download `voicechat_client.smod` from the [latest release](../../releases/latest). If your phone saves it as a `.zip`, rename it so it ends in `.smod`.
2. In Starling, open **Mods** and import the file.
3. Turn the mod on, press **Compile** and wait a few minutes.
4. Restart the game and join a server with voice chat.
5. When your phone asks "Allow Starling to record audio?", press **While using the app**.

## Voice chat in your own world (LAN)

There is a second mod, **Voice Chat (server + LAN)**. It gives voice chat to the worlds you open to LAN in Starling.

| Who | Mods |
|---|---|
| The player who opens the world | `voicechat_client.smod` and `voicechat_server_lan.smod` |
| Everyone who joins | Only `voicechat_client.smod`, or Simple Voice Chat 2.4 to 2.7 |

1. Install both mods like above, and press **Compile** once.
2. Open your world, then **World Options > LAN: ON > Apply Changes**.
3. Your friends join from the same Wi-Fi. Voice chat connects by itself.

- Stay in the game while friends play. Android stops the whole world a few seconds after you leave Starling, and it goes on when you come back.
- Voice uses its own UDP port, a new one each time. A tunnel that only carries the game's port won't carry voice.

## Voice chat on a server

The same `voicechat_server_lan.smod` also works on a standalone **Sunrise server**. Players join with `voicechat_client.smod` or Simple Voice Chat 2.4 to 2.7.

It does not run on Paper, Spigot, Fabric or other Java servers. Use the original [Simple Voice Chat](https://modrinth.com/plugin/simple-voice-chat) there. This client mod works with it.

1. Build the server's engine with the mod inside, from this repository's `server` folder, as [Sunrise's guide](https://github.com/sunrise-org/sunrise/blob/main/docs/hosting.md#native-server-export) shows.
2. Open UDP port **24454** in your firewall or router, next to the game's own port.
3. Start the server once. Its voice settings are then in `config/voicechat/voicechat-server.properties`.

- If your host gives you only one port, set `port=-1` there: voice then uses the game's port number, over UDP.
- `backwards_compatibility=false` lets only Simple Voice Chat 2.7 in.
- `force_voice_chat=true` kicks players who have no voice chat.

## Good to know

- There is no invite button yet. Type `/voicechat invite NAME` in the chat instead.
- If nobody hears you, check that Starling is allowed to use the microphone: in your phone's settings, open Apps > Starling > Permissions > Microphone. Voice chat starts using it right away.

## Build the .smod yourself

You need Python. This packs the source; Starling compiles it when you press Compile.

```
python -I tools/pack.py client dist/voicechat_client.smod
python -I tools/pack.py server dist/voicechat_server_lan.smod
```

| Folder | What is in it |
|---|---|
| `client` | The voice chat mod |
| `server` | The server + LAN mod |
| `client/vendor` | Libraries that Starling's build service doesn't have |
| `libtest` | A small test mod: checks the libraries, microphone and speaker on a phone |
| `tools` | Scripts that pack and check the mod |

## License

The code and pictures made for this project are under the [MIT License](LICENSE). These parts are not:

- Simple Voice Chat is "All Rights Reserved" by Max Henkel. This project is a separate program written in Rust that speaks the same network protocol, with its own code and pictures. Setting names, translation keys and many short button labels are the same.
- The libraries in `client/vendor`, `server/vendor` and `libtest/vendor` keep their own licenses, found in their folders.
- The MP3 code in `client/src/mp3` is based on rusty_mp3 (Apache 2.0, see `client/src/mp3/license.rs`).
- The automatic gain control is a port of SpeexDSP's (BSD, see [SPEEXDSP-LICENSE.txt](SPEEXDSP-LICENSE.txt)).
