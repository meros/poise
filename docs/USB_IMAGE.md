# Try Poise from a USB stick

The USB image is a small Linux with Poise that starts from a stick and leaves the computer as it is. It
is for trying Poise on a graphics card that nobody has tried yet, above all from AMD and NVIDIA. A
checklist opens at the start, goes through ten things with you and makes a report.

- [What you need](#what-you-need)
- [Get the image](#get-the-image)
- [1. Before you start, in Windows](#1-before-you-start-in-windows)
- [2. Write the stick](#2-write-the-stick)
- [3. Start from the stick](#3-start-from-the-stick)
- [4. Try Poise](#4-try-poise)
- [If something goes wrong](#if-something-goes-wrong)
- [5. Afterwards](#5-afterwards)
- [What it does and does not do](#what-it-does-and-does-not-do)
- [Pass the image on](#pass-the-image-on)
- [Change the image](#change-the-image)

## What you need

- A PC with an Intel or AMD processor, UEFI and 4 GB of memory. Nearly every PC of the last ten years has
  them.
- A USB stick of 8 GB or more. The image is about 3.5 GB. **Everything on the stick is erased.**
- About 45 minutes.

| Graphics card | Line in the first menu |
| --- | --- |
| NVIDIA GeForce GTX 16 series, RTX 20 series and newer | The first |
| AMD and Intel | The first |
| NVIDIA GeForce GTX 10 series, GTX 900 series and older | The third, "for older NVIDIA cards" |

The first line has NVIDIA's own driver, version 620.85.02, with its open kernel module. That module works
[from the Turing generation on](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/620.85.02/README.md),
and this series [no longer has](https://forums.developer.nvidia.com/t/unix-graphics-feature-deprecation-schedule/60588)
Maxwell, Pascal and Volta, the generations before it. The newest GeForce cards in
[its list](https://download.nvidia.com/XFree86/Linux-x86_64/620.85.02/README/supportedchips.html) are the
RTX 50 series. For older cards the third line uses nouveau, the driver that comes with Linux. It is slower.

## Get the image

There is no download ([why](#pass-the-image-on)). Build it on a Linux computer with
[Nix](https://nixos.org), from a checkout of this repository:

```sh
dev/usb-image/build.sh                # the Poise of this checkout, and main to go back to
dev/usb-image/build.sh <commit>       # another commit to try, such as the one of a branch
```

This makes `target/usb-image/poise-usb-<commit>.img`.

## 1. Before you start, in Windows

**Find your recovery key first.** Windows can encrypt its disk with BitLocker, which Windows Home calls
*Device encryption*. It is often on without anybody having chosen it. After a change of Secure Boot, and
sometimes after a start from a stick, Windows can ask for a recovery key of 48 digits. Without the key you
cannot get to your files, and Microsoft cannot make a new one.

1. See if it is on. Type `BitLocker` in the start menu and choose *Manage BitLocker*. In Windows Home, look
   at Settings > Privacy & security > Device encryption. If it is off, go on with Secure Boot below.
2. Open <https://aka.ms/myrecoverykey>, or <https://aka.ms/aadrecoverykey> for an account of work or
   school. Write the key down on paper, or keep it on your phone.
   [Microsoft says where else it can be](https://support.microsoft.com/en-us/windows/security/encryption/find-your-bitlocker-recovery-key).
   **If you do not find it, stop here.**
3. Tell BitLocker to pause. Right-click the start button and choose *Terminal (Admin)*, or *Windows
   PowerShell (Admin)* in Windows 10. Type:

   ```bat
   manage-bde -protectors -disable C: -RebootCount 0
   ```

   The disk stays encrypted, but anybody with the computer can read it until you
   [turn the protection on again](#5-afterwards).

**Turn Secure Boot off for the time.** The image is
[not signed](https://wiki.nixos.org/wiki/NixOS_Installation_Guide), so a computer with Secure Boot refuses
to start it.

1. Hold Shift and choose *Restart* in the start menu. Then choose Troubleshoot > Advanced options > UEFI
   Firmware Settings > Restart.
2. Find *Secure Boot*, usually under Security, Boot or Authentication, and set it to *Disabled*. Change
   nothing else. In particular, leave the boot order alone: Windows can ask for the recovery key after that
   too.
3. Save and exit.

[Microsoft's page](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/disabling-secure-boot)
has more about it.

## 2. Write the stick

### In Windows, with Rufus

1. Get Rufus from <https://rufus.ie> and start it.
2. *Device*: your stick. Pull out other sticks and disks first, and look twice: everything on it is erased.
3. *Boot selection*: press *SELECT* and choose the `.img` file. Press *START*.
4. If Rufus asks how to write the image, choose **Write in DD Image mode**. Its own suggestion, *ISO Image
   mode*, does not work with this image.

### In Windows, with balenaEtcher

Get it from <https://etcher.balena.io>. Choose *Flash from file*, then the stick, then *Flash!*. It always
writes the image as it is, so there is no mode to choose.

After either program, Windows may say that a drive has to be formatted before you can use it. Choose
**Cancel**. The stick is fine: Windows cannot read one part of it.

### In Linux

```sh
dev/usb-image/write-stick.sh                                     # the sticks, with their names and sizes
sudo dev/usb-image/write-stick.sh poise-usb-<commit>.img <name> <size>
```

The name and the size are on the second line of what the first command prints. The script writes only to a
removable USB disk that is not in use by this system, and then reads the stick back.

## 3. Start from the stick

Plug the stick into the computer itself, not into a hub. Plug the screens into the graphics card that you
want to try.

**From Windows:** press Windows+R, type `shutdown /r /o /t 0` and press Enter. The computer restarts at
once into a blue menu. Choose *Use a device*, then the USB stick. Not every computer has that choice. If
yours does not, use a key.

**With a key:** turn the computer on and press the key for the boot menu again and again.

| Maker | Key |
| --- | --- |
| Acer, Dell, Gigabyte, Lenovo | F12. On some Lenovo laptops Fn+F12, or the small Novo button |
| ASRock, MSI | F11 |
| ASUS | F8 for a motherboard, Esc for a laptop |
| HP | F9, or Esc and then *Boot Device Options* |

It differs between models. The manual of the computer, or of its motherboard, has the right one.

Choose the line with the stick, and the one that says *UEFI* if there are two. Then the menu of the image
appears. Its first line starts by itself after 15 seconds:

| Line | What it starts |
| --- | --- |
| Poise ... **to try** | The Poise that is to be tried |
| Poise ... **from main, the way back** | The Poise that has passed its tests. Use it to compare, or if the first line does not work |
| Poise ... **to try, for older NVIDIA cards** | The same as the first, with nouveau in place of NVIDIA's driver |

## 4. Try Poise

After about a minute you see a desktop with a bar at the top and the checklist. Choose the keyboard first:
the button changes between English and Swedish, and so does *Keyboard* in the bar.

For each thing choose *Fine*, *Something is wrong* or *Not tried*, and write a note if you like. The ten
things are the screens, moving windows, a video, screens off and sleep, a text console, colours, a game,
another mode, a second screen, and changing between the two Poises. What matters most comes first, so a
report from halfway helps too.

A graphics card cannot do everything. When a button asks for something that yours cannot do, a message says
so, and the report has it too.

At the end you see the whole report. Choose *Save it on the stick*, then *Turn the computer off*. Pull the
stick out once the computer is off.

The bar also has a terminal, a browser, files and Wi-Fi. These keys help:

| Keys | What they do |
| --- | --- |
| Windows+Return | Terminal |
| Windows+D | All programs |
| Windows+Q | Close the window |
| Windows+C | The checklist |
| Windows+Space | English or Swedish keyboard |
| Windows+M, Windows+Shift+M | Change to main; change to the Poise to try. The windows stay open |

## If something goes wrong

| What you see | What to do |
| --- | --- |
| The stick is not in the boot menu, or a message about security or a signature | Secure Boot is still on, or the stick was written in the wrong mode |
| The screen stays black, but the computer runs | Wait two minutes, then press **Ctrl+Alt+F2**. A menu appears: `2` starts the Poise from main, `3` shows and saves the report, `5` turns the computer off |
| Nothing happens on Ctrl+Alt+F2 either | Hold the power button until the computer is off. Start from the stick again and choose the **second line** |
| The second line stays black too | Try the third line, and please [tell us](#send-the-report) |
| You have had enough | Turn the computer off and pull the stick out |

A report that is not saved is lost when the computer goes off. If you had to hold the power button, write
down what you did, what you saw and the name of the graphics card. That helps as well.

## 5. Afterwards

1. Turn the computer off and pull the stick out. Nothing on the computer's disks has changed.
2. Turn Secure Boot on again, on the same page of the firmware where you turned it off. On some computers
   you choose *Custom* first and load the keys that the computer came with.
3. Start Windows. If you paused BitLocker, open *Terminal (Admin)* again and type:

   ```bat
   manage-bde -protectors -enable C:
   ```

### Send the report

Plug the stick in while Windows runs. The report is a text file on the drive **POISEREPORT**. If Windows
wants to format another drive, choose *Cancel*.

Read it first. Serial numbers, addresses, names of networks and titles of windows are taken out, but no
program finds everything. Then attach it to a [new issue](https://github.com/meros/poise/issues/new), or
to the one that asked you to try, with the name of your graphics card. An issue is public.

To use the stick for something else, let Rufus format it with *Non bootable* as the boot selection.

## What it does and does not do

- **Disks.** The computer's disks are never mounted, and from the start the kernel refuses to write to them.
  No account on the image can change that.
- **Firmware and clock.** It does not set the computer's clock, and writes no crash logs to its firmware.
  What you change there yourself, such as Secure Boot, stays until you change it back.
- **Reports.** They go to the stick, and only when you say so. Nothing is sent, and there is no telemetry.
- **Everything else** is in memory and gone when the computer is off: Wi-Fi passwords, the browser's
  history, your answers.

## Pass the image on

The image holds NVIDIA's driver, which is not free software. [Its
licence](https://www.nvidia.com/en-us/drivers/nvidia-license/linux/) allows passing it on for use with an
open source kernel, provided that "the binary files thereof are not modified in any way" and that everybody
who gets it gets the licence too. The text is on the image as `NVIDIA-LICENSE.txt`. But nixpkgs changes in the
driver's files where they look for libraries, and the licence does not say whether that counts. So the
project does not offer the image for download.

## Change the image

Everything is in `dev/usb-image/`:

| File | What it holds |
| --- | --- |
| `build.sh`, `image.nix` | How the image is made, and the system on it |
| `steps.py`, `actions.py` | The things to try, and what the buttons do |
| `checklist.py`, `report.py` | The window, and the report |
| `live-console.sh` | The menu on a text console |
| `write-stick.sh` | Writes an image to a stick, in Linux |
| `test.py` | Tests of what needs no computer to start. `just check` runs them |
| `try-in-qemu.py` | Starts an image in a virtual machine and goes through all of it. Needs KVM |

After a change, build an image and try it:

```sh
dev/usb-image/build.sh
dev/usb-image/try-in-qemu.py target/usb-image/poise-usb-<commit>.img target/usb-image/tried
```

This shows that the image starts, and that the list, the report and the way back work. A virtual machine
has no NVIDIA or AMD card and no Secure Boot, and says nothing about tearing or sleep.
