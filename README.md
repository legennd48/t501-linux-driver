# T501 Linux userspace driver

A Linux userspace driver for the SZ PENG YI T501 tablet, USB ID `08f2:6811`.
It enables the tablet's full drawing area and provides pen pressure, both pen
buttons, 12 physical buttons, and the 10 printed soft keys.

## Compatibility

**Verified:** Ubuntu 26.04, Linux 7.0, GNOME on Wayland, on the SZ PENG YI T501
(`08f2:6811`).

**Likely to work:** maintained Linux distributions whose kernel provides
`hidraw` and `uinput`, and which use `udev` plus a `systemd --user` session.
Examples include current Ubuntu, Debian, and Fedora Workstation releases. The
driver's pen and keyboard input is delivered through standard Linux input
devices; desktop-specific media and show-desktop actions depend on the
desktop's key bindings. Other tablet models and USB IDs are not supported.

Building requires Rust 1.85 or newer and Cargo (Rust 2024 edition).

## License

Licensed under GNU GPL version 3 or (at your option) any later version. See
[`LICENSE`](./LICENSE) for the full license text.

## How it works

The user service opens the tablet's hidraw interfaces and sends four HID
feature reports that switch the tablet into full-area mode. It does not reset
the USB device or detach any kernel driver. It decodes the tablet's reports and
creates three virtual input devices with `uinput`:

- **T501 Pen** reports absolute X/Y position, pressure, pen proximity/contact,
  and the two stylus buttons.
- **T501 Pad** reports physical-button and soft-key keyboard actions.
- **T501 Pad Mouse** reports wheel scrolling and right-click actions.

The drawing coordinates use a `0..4095` range on both axes. The tablet encodes
its soft-key strip separately using high Y values; those taps are translated
into one action per contact and do not move the pen cursor. Pen pressure is
scaled from the tablet's raw pressure values. On shutdown or unplug, virtual
keys, buttons, and pen state are released.

## Install

Run from the project directory:

```sh
./packaging/install.sh
```

The script builds and installs the binary and systemd user service. It prints
the exact `sudo` command needed to install the udev `uaccess` rule; run that
command once, then unplug and reconnect the tablet. The driver itself runs as
the logged-in user and must not be launched with `sudo`.

Check service status and logs:

```sh
systemctl --user status t501-driver.service
journalctl --user -u t501-driver.service -f
```

After updating the source, run the install script again and restart the service:

```sh
systemctl --user restart t501-driver.service
```

## Default physical-button mapping

The configuration maps report bits measured for this tablet to the printed
button actions:

| Button | Action |
| --- | --- |
| E | `e` |
| B | `b` |
| Ctrl− | `ctrl_minus` |
| Ctrl+ | `ctrl_plus` (Ctrl+Shift+=) |
| `[` | `left_bracket` |
| `]` | `right_bracket` |
| Wheel up | `scroll_up` |
| Tab | `tab` |
| Wheel down | `scroll_down` |
| Space | `space` |
| Ctrl | `ctrl` |
| Alt | `alt` |

The two unobserved report bits, `1024` and `2048`, are ignored. This is based on
the physical buttons' observed report bits rather than assuming that the
vendor's bit numbers match this tablet's report stream.

The ten soft keys, from left to right, map to mute, volume up, volume down,
launch-media-player, play/pause, previous track, next track, show desktop,
calculator, and screenshot. The music key sends `KEY_MEDIA` for the desktop's
configured media player. The home key sends Super+D, GNOME's show-desktop
shortcut.

## Configuration

The first start creates `~/.config/t501/config.toml`. `[buttons]` maps raw
button bits to actions; `[soft_keys].actions` lists the ten soft-key actions
from left to right. Edit the file and restart the service to apply changes.
The existing `ctrl_equal` name remains accepted as an alias for `ctrl_plus`.
Older unmodified default button maps are upgraded automatically; custom
mappings are not overwritten.

Example:

```toml
[buttons]
"128" = "ctrl_minus"
"256" = "ctrl_plus"
"4096" = "b"
"8192" = "right_bracket"

[soft_keys]
actions = [
  "mute", "volume_up", "volume_down", "music", "play_pause",
  "previous", "next", "home", "calculator", "screenshot",
]
```

Actions may be built-in names, `none`, `key:KEY_NAME`, or
`chord:KEY_NAME+KEY_NAME`. Chords press modifiers before other keys and release
them after other keys. Wheel actions use `scroll_up` and `scroll_down`.
