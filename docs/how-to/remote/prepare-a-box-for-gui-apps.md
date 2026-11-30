---
title: Prepare a box for GUI apps
description: Install the system packages a box needs to run desktop apps with gui true, and the video library that keeps their windows fast.
kind: how-to
---

Use this on a Linux or Windows box that will run services with `gui: true`, after [Prepare a box](prepare-a-box.md). A Linux box needs no desktop, no screen and no graphics card, and its daemon may run over SSH. A Windows box shows the apps on its own desktop.

::::tabs{sync="os"}
:::tab[Linux]
Install the libraries that `devlanes-gui` needs, and Xwayland for apps that only speak X11, such as Java Swing apps. Xwayland also needs the EGL library, the last package of each line, even on a box without a graphics card:

```console title="on the box: Debian and Ubuntu"
$ sudo apt install libpixman-1-0 libxkbcommon0 xkb-data xwayland libegl1
```

```console title="on the box: Fedora"
$ sudo dnf install pixman libxkbcommon xkeyboard-config xorg-x11-server-Xwayland libglvnd-egl
```

```console title="on the box: Arch"
$ sudo pacman -S pixman libxkbcommon xkeyboard-config xorg-xwayland libglvnd
```

Then install OpenH264, which sends the windows as video:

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

If GUI services already run on the box, restart them, such as with `devlanes restart desktop`.
:::
:::tab[Windows]
Viewers drive the box's own pointer and keyboard: a viewer's click, key or text brings the app to the front and takes the focus from the window you are using, so keys you are typing go to the app, and a viewer's copied text replaces your clipboard ([Windows](../../reference/windows.md#gui-apps-share-the-desktop)).

The apps open their windows on the box's desktop, so the daemon has to run in the desktop session of a user signed in at the box, not as administrator. A daemon started over SSH cannot reach the desktop. Sign in at the box, then install the daemon from a terminal there, so it starts at each sign-in:

```console title="on the box, in a terminal on its desktop"
$ devlanes daemon install
```

Windows has H.264 built in, except N editions without the Media Feature Pack, which send windows uncompressed.
:::
::::

## Check the box

Once the project with `gui: true` has started on the box, run:

```console title="on the box"
$ devlanes doctor
```

Its `gui` lines say whether `devlanes-gui` runs, whether the box can send windows as H.264 video, and on Windows whether other machines can see the windows.

## If X11 apps do not start

`devlanes status` on the box says why on the service when Xwayland cannot start. When it is not installed, or the EGL library is missing, install the packages above and restart the service. When `/tmp/.X11-unix` is missing, create it, then restart the service:

```console title="on the box"
$ sudo install -d -m 1777 /tmp/.X11-unix
$ devlanes restart desktop
```

Under WSLg that folder is read-only, and X11 apps cannot run there.

## If your own machine runs Linux

The viewer on your own Linux machine needs Pixman and xkbcommon, which a desktop has. It shows video only with OpenH264 2.6 or 2.7: on Ubuntu 24.04, Ubuntu 22.04 and Debian 12 a box's windows reach it uncompressed, which needs a fast network, while a viewer on macOS or Windows gets video from the same box. Run `devlanes doctor` on your machine to see which it has. [Limits](../../reference/limits.md#gui-apps) lists the releases.

## Related

- [Run a desktop app and open its windows](../services/desktop-apps.md)
- [GUI apps](../../concepts/gui-apps.md)
- [Prepare a box](prepare-a-box.md)
