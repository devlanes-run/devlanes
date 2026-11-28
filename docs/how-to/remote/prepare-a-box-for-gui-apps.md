---
title: Prepare a box for GUI apps
description: Install the system packages a box needs to run desktop apps with gui true, and the video library that keeps their windows fast.
kind: how-to
---

Use this on a box that will run services with `gui: true`, after [Prepare a box](prepare-a-box.md). The box needs no desktop, no screen and no graphics card, and its daemon may run over SSH.

::::tabs{sync="os"}
:::tab[Linux]
Install the libraries that `devlanes-gui` needs, and Xwayland for apps that only speak X11, such as Java Swing apps:

```console title="on the box: Debian and Ubuntu"
$ sudo apt install libpixman-1-0 libxkbcommon0 xkb-data xwayland
```

```console title="on the box: Fedora"
$ sudo dnf install pixman libxkbcommon xkeyboard-config xorg-x11-server-Xwayland
```

```console title="on the box: Arch"
$ sudo pacman -S pixman libxkbcommon xkeyboard-config xorg-xwayland
```

Then install OpenH264, which sends the windows as video. Without it they travel as uncompressed pictures, which works on a fast network and is slow on others:

```console title="on the box: Debian 13 and Ubuntu 26.04"
$ sudo apt install libopenh264-8
```

```console title="on the box: Debian 12 and Ubuntu 24.04"
$ sudo apt install libopenh264-7
```

```console title="on the box: Ubuntu 22.04"
$ sudo apt install libopenh264-6
```

```console title="on the box: Fedora"
$ sudo dnf install --enablerepo=fedora-cisco-openh264 openh264
```

```console title="on the box: Arch"
$ sudo pacman -S openh264
```

Restart the GUI services afterwards, as `devlanes restart desktop` does for one.
:::
::::

devlanes has no GUI host for macOS or Windows boxes; there a `gui: true` service runs with its windows on the box's own desktop.

## Check the box

```console title="on the box"
$ devlanes doctor
```

Its `gui` lines say whether `devlanes-gui` runs, and whether this machine can send and show windows as H.264 video.

## If your own machine runs Linux

The viewer that shows the windows on your machine needs Pixman and xkbcommon too, which a Linux desktop has. To show the windows as video it needs OpenH264 2.6 or 2.7, the version of Debian 13 and Ubuntu 26.04; with an older one, a box's windows reach it as uncompressed pictures. [Limits](../../reference/limits.md#gui-apps) lists the versions per release.

## Related

- [Run a desktop app and open its windows](../services/desktop-apps.md)
- [GUI apps](../../concepts/gui-apps.md)
- [Prepare a box](prepare-a-box.md)
