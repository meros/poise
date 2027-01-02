# Quirks

Drivers, screens and apps do things that no documentation tells. Other compositors found most of these the
hard way. This page lists those that matter to Poise, and what holds each one: a **rule** for whoever changes
the code, a **test**, or an **issue** while neither is in place. Read the part for your area before you change
code for screens, graphics, devices or a protocol.

- [Screens: what a card refuses](#screens-what-a-card-refuses)
- [Screens: plugs, links and sleep](#screens-plugs-links-and-sleep)
- [Screens: colour and HDR](#screens-colour-and-hdr)
- [Screens: time](#screens-time)
- [Graphics cards and buffers](#graphics-cards-and-buffers)
- [More than one graphics card](#more-than-one-graphics-card)
- [Devices](#devices)
- [Apps](#apps)
- [What does not concern Poise](#what-does-not-concern-poise)
- [Adding one](#adding-one)

## Screens: what a card refuses

| What goes wrong | Where it was seen | What holds it |
| --- | --- | --- |
| A mode passes its test with a plain buffer, and the first real frame is refused: compressed layouts and 10 bits need more bandwidth. The screen stays dark | [Older Intel with two screens](https://gitlab.gnome.org/GNOME/mutter/-/commit/9fab8410d794344b6d953e577b1dedbb21b855b2), [niri](https://github.com/niri-wm/niri/commit/0bed2538351824ac31e20fad186099612c1af4ce) | On a refusal, plainer layouts first (`poise-buffer`, `layouts.rs` and `swapchain.rs`), then a lower mode. `dev/run-vkms.sh`, and on the fake card `a_mode_is_tested_with_a_real_picture` (`poise-kms/src/screen/tests.rs`) |
| Overlay layers change colours, stop flips or make tests slow | [Intel](https://github.com/KDE/kwin/commit/f67cedb5befa4f758453fea2c0a55c94e1e843c8), [NVIDIA](https://github.com/KDE/kwin/commit/c8465e96be7719e5956ab9453d26c13fc0217d37), some AMD | `output * overlays off` turns them off, and with NVIDIA's own driver they are off (`quirks.rs` in `poise-backend`). A frame is not tested first: a layer that is refused is drawn, `a_refused_layer_is_drawn_instead` (`poise-kms/src/screen/tests.rs`), and not asked for again for about a second, then longer each time: `what_was_refused_rests_for_longer_each_time` (`poise-render/src/frame_plan/tests.rs`) |
| A layer for a window lies behind the drawing, or in front of the pointer | By `zpos`, which another program can change on some drivers | Poise uses only those in between: `a_layer_for_a_window_lies_between_the_drawing_and_the_pointer` (`poise-kms/src/screen/tests.rs`) |
| A layer does not blend | Drivers without `pixel blend mode` | Only windows without see-through parts get one: `what_goes_where` (`poise-render/src/frame_plan/tests.rs`) |
| A window leaves its layer, and around what changed in that frame an old picture shows | Poise, found with #273 | What a layer showed is drawn again once: `nothing_old_comes_back` (`poise-render/src/frame_plan/tests.rs`) |
| The screen goes black for 0.2 s when a frame repeats a property of the connector, though its value is the same | [Samsung TVs](https://github.com/hyprwm/aquamarine/commit/e33e0d8da2fa99efc34d38da112361146c0cb00e) | Rule: a frame sends no connector property that is the same. Test: `poise-kms/src/plan/tests.rs` |
| A commit is refused because it sets `max bpc` | [Radeon 890M, built-in panel](https://github.com/hyprwm/aquamarine/commit/5a9a6da9dd31efd3c4141abf034c74a5e00a0fd9) | Asked with the first HDR frame before the screen goes dark; HDR goes without more bits then. Test: `poise-kms/src/screen/tests.rs`. `poise-kms` sends it only with a mode |
| A commit is refused because it has a fence | [NVIDIA](https://github.com/KDE/kwin/commit/50899f3f34bacb70c5fcdc0e6dea1803400d0b60) | The same frame goes again without it, and from then on Poise waits itself: `a_driver_that_takes_no_fence_has_the_frame_wait` (`poise-kms/src/screen/tests.rs`) |
| A larger mode is refused while the buffer has the old size | [virtio-gpu](https://github.com/hyprwm/aquamarine/commit/e68b8002b3c17478274d5e57002e460ccaf164a8) | Rule: a mode is tested and set with a buffer of its own size |
| The cursor's layer cannot be turned off while tearing | [KWin](https://github.com/KDE/kwin/commit/21b11326959431073ca9a3d2a63e975be66ced00) | Rule: cursor layer off first, then tear, and never together with a mode |
| Two screens take the same cursor layer | [Drivers that offer it to all](https://github.com/KDE/kwin/commit/769f7981228a63417216e25e4cda8f763a268afe) | Rule: a layer is claimed. `two_screens_never_have_the_same_layer` (`poise-kms/src/screen/tests.rs`) |
| The cursor is upside down or off its place in a virtual machine | [KWin](https://github.com/KDE/kwin/commit/3289b5c54e27920e8e3123cdca6c8b4b21acf9af) | The kernel hides the layer from Poise there, and Poise draws the pointer. Rule: hotspots and a plain buffer come together |
| A turned picture is broken | [Older AMD](https://github.com/KDE/kwin/commit/e3cae44be8347e4c0df058bab04f3fba4bca6050) | Not looked for. See [#302](https://github.com/meros/poise/issues/302) |
| A test answers `EBUSY`, which says nothing about the state | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/99da6ccc87c2439b19c9298df6b72b29bbab89bb), with `NONBLOCK` in the test | Rule: a test has no `NONBLOCK`; `EBUSY` means "again at the next refresh". `poise-kms` tells it apart from a refusal: `Refusal::Busy` |

## Screens: plugs, links and sleep

| What goes wrong | Where it was seen | What holds it |
| --- | --- | --- |
| A card has fewer CRTCs than connectors, so with one monitor too many not all can be lit | Most cards: two to four CRTCs, and docks with more ports | Those that are lit stay, and the last in line stays dark until one goes: `three_monitors_on_two_crtcs_light_two` (`poise-harness/tests/plugs_on_card.rs`) |
| No picture after a cable or dock lost its link, until a mode is set again | [The kernel's rule for `link-status`](https://docs.kernel.org/gpu/drm-kms.html#standard-connector-properties), [KWin](https://github.com/KDE/kwin/commit/6d8f78b2c579cada21e795a9c386068dd0168ac8) | `drm/link.rs` sets the mode again, and a lower one if the link fails again soon. `dev/run-vkms.sh`. Test on the fake card with [#276](https://github.com/meros/poise/issues/276) |
| A VR headset becomes a screen | [`non-desktop`](https://docs.kernel.org/gpu/drm-kms.html#standard-connector-properties) | Issue [#301](https://github.com/meros/poise/issues/301) |
| Poise is sideways on a panel that is mounted turned | [`panel orientation`](https://docs.kernel.org/gpu/drm-kms.html#standard-connector-properties) | Issue [#302](https://github.com/meros/poise/issues/302) |
| A TV names its shape as its size, and gets a scale of 2 | [Six sizes known to Mutter](https://gitlab.gnome.org/GNOME/mutter/-/blob/6d3c12c6f6ee1254724469fb0dd99f512d7fd55b/src/backends/meta-monitor-manager.c#L1670-1683) | Issue [#303](https://github.com/meros/poise/issues/303) |
| An interlaced mode is taken for an ordinary one | TVs, capture boxes | Issue [#304](https://github.com/meros/poise/issues/304) |
| A screen that is turned off seems unplugged for 2 to 3 s | [Mutter](https://gitlab.gnome.org/GNOME/mutter/-/commit/313860e2fab15249337f70d0c298dd02b903c7b9), which [no longer waits](https://gitlab.gnome.org/GNOME/mutter/-/commit/87848fac2d13e9ce5b7433d50086be0af0a28c2b) | Rule: windows go back where they were, and an unplug does not change whether a screen is wanted lit. Test with [#276](https://github.com/meros/poise/issues/276) |
| A USB-C port is stuck until a restart, because the CRTC of the last screen stayed on | [Intel](https://github.com/KDE/kwin/commit/a997ec5a87ffc322a42e7ca1da5bed0466c30ead) | Rule: a CRTC is turned off with its screen, the last one too |
| A screen stays dark though another choice of CRTCs lights all. Which ones fit can change while running | [USB-C](https://github.com/hyprwm/aquamarine/commit/53e15bb9f25f878c109b86eeb59b99503b3a46f4) | Poise takes the first that fits. [#276](https://github.com/meros/poise/issues/276) |
| After a console switch another program has moved or changed everything | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/324eeaa0cd0014c7ec7b8a3a700fb712a83f3c4a) | Rule: nothing is known after a pause. All is turned off, set again, and the connectors are read anew |
| The card is not given back after a pause | [cosmic-comp](https://github.com/pop-os/cosmic-comp/commit/61e677e39f7f4bf6e48cc46a68a3f86e96794d2f) | Poise keeps trying, and does not open it anew. [#276](https://github.com/meros/poise/issues/276) |
| One dock sends many events, and each look at the connectors takes long | [aquamarine](https://github.com/hyprwm/aquamarine/commit/0380f3d970ba30971b277ac4047b5c949b9132b2) | Test with [#276](https://github.com/meros/poise/issues/276) |
| A 5K screen shows up as two, one of them dead | [Apple Studio Display](https://github.com/hyprwm/aquamarine/commit/b91f570bb7885df9e4a512d6e95a13960a5bdca0) | Test with [#276](https://github.com/meros/poise/issues/276) |

## Screens: colour and HDR

| What goes wrong | Where it was seen | What holds it |
| --- | --- | --- |
| Colours are off because another desktop left its tables in the card | [Hyprland after KWin](https://github.com/hyprwm/aquamarine/commit/6f406e87d8f3acffc1ba615f213478fd27405485) | The first frame on a screen of which nothing is known clears them. Test: `poise-kms/src/screen/tests.rs` |
| The desktop is washed out: RGB is taken for the small range | [NVIDIA](https://github.com/KDE/kwin/commit/141c6fe3e7640aebd3ded58251a6c6a1701a3e23) | `poise-kms` says full range for each layer in RGB. Test: `poise-kms/src/screen/tests.rs` |
| Night light looks different with the old gamma call and with `GAMMA_LUT` | [amdgpu, nouveau](https://github.com/KDE/kwin/commit/58f3a46457cea7e2b92ee5316aab7ec3a365e1da) | Poise uses `GAMMA_LUT`, with as many steps as the card has. Not compared on such a card yet |
| A gamma table is applied by a mere test | [amdgpu](https://github.com/KDE/kwin/commit/d2df32c9c664023bb6a1409dbaecbd3078dbaaec) | Rule: a table is not in a test that may be dropped. Test: `poise-kms/src/plan/tests.rs` |
| A card without a gamma table refuses the whole commit | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/3a4773d89a465841e5fdecbe420f1ab6c0041277) | The same frame goes without the ramp, and night light is told that it failed. Test: `poise-kms/src/screen/tests.rs` |
| `CTM` and `DEGAMMA_LUT` leave out the cursor | [NVIDIA](https://github.com/KDE/kwin/commit/fe5db7f97d25362c3fe63cfa07c183e666536455) | Rule: they are not used for looks |
| More than 8 bits a colour fails behind docks | [KWin](https://github.com/KDE/kwin/commit/099a1cc31f3d7eff8c7631ec45ddbf260747f68a) | Rule: more bits only for HDR |
| Commits fail with `content type` | [KWin](https://github.com/KDE/kwin/commit/b05fa94d327a61a61da56a59d8fadd4662c94a5b) | Rule: it is not set |

## Screens: time

| What goes wrong | Where it was seen | What holds it |
| --- | --- | --- |
| A flip has the time 0, or one ahead of the clock | [niri](https://github.com/niri-wm/niri/commit/202406aadfb710a4c6272c08455007e1a08f800b), [Umbriel](https://github.com/noctalia-dev/umbriel/commit/27197d51923c2b884d02324dba3821d8406dbe07) | Issue [#307](https://github.com/meros/poise/issues/307). Test with [#275](https://github.com/meros/poise/issues/275) |
| A flip never comes, or nobody hears of it | After a hang of the graphics card, or a sleep | After 0.5 s the next frame is drawn. The screen may show either picture until then, so no app gets its buffer back before. Test: `poise-kms/src/in_flight/tests.rs` |
| A flip has the sequence 0, and its time is the computer's own | [NVIDIA](https://github.com/hyprwm/aquamarine/commit/30213169fb17ce13cfc25fbff0193a032655cd8a) | Issue [#307](https://github.com/meros/poise/issues/307) |
| A tearing frame is reported as in step | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/08495d2596acf1d4b7fbc779e0666473b1da83e5), [Weston](https://gitlab.freedesktop.org/wayland/weston/-/commit/1c8af90ca3572d2bd7918af59da510f7f968398e) | Issue [#307](https://github.com/meros/poise/issues/307) |
| A commit without a picture layer has no true time | [amdgpu](https://github.com/KDE/kwin/commit/0b3d38e437e07fdd3a59da1e3247081eb292b9e9) | Rule: the pacing learns nothing from it |
| How long a commit took says nothing | [NVIDIA](https://github.com/pop-os/cosmic-comp/blob/b90ed7e4979715d4f82050e5de825928d226757b/src/backend/kms/surface/timings.rs#L379) | Rule: a pacer that cannot learn starts early |
| With variable refresh, a cursor on its layer disturbs the rate | [amdgpu](https://github.com/KDE/kwin/commit/656313455bb4ea95a10f20681189db85cc18f555) | A cursor that moves alone waits for the next picture, at most 1/30 s (`drm/vrr.rs`). KWin draws the cursor instead, which has the whole picture drawn for each move and keeps a fullscreen app off the main layer |
| Variable refresh flickers at the lowest rate | [cosmic-comp](https://github.com/pop-os/cosmic-comp/commit/a2dda33abe9b9fac69812e4dd8a7abdd8fdf394e) | Only fullscreen by default. Rule: a margin to the lowest rate, with [#275](https://github.com/meros/poise/issues/275) |

## Graphics cards and buffers

| What goes wrong | Where it was seen | What holds it |
| --- | --- | --- |
| The card is reset after a hang, and the picture never comes back | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/261d6998fb7461fcdf6cf66a57863b8ed505a67c) | Vulkan starts anew. OpenGL: issue [#308](https://github.com/meros/poise/issues/308) |
| A format can be read but not drawn into | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/484e2484469178e1a0e3628296093a4f934ccd68) | A screen gets only what the renderer can draw into, also when the driver chooses the layout. Tests: `poise-buffer/src/layouts.rs`, `drawn_formats.rs` |
| After a commit that failed, old parts of the picture stay | [niri](https://github.com/niri-wm/niri/commit/e057f86b4751c72d206ccff913673727791ae4d8) | After a frame that was not shown, or was drawn twice, all of the next one is drawn into each buffer. Test: `poise-buffer/src/swapchain.rs` |
| Glitches, because the driver does not say when a buffer is done | [NVIDIA](https://github.com/KDE/kwin/commit/51ff2e4c32b6e061992b5a6ae2ed126110a3b628) | Where there is no fence for others, GL waits for each frame before it is shown (`GlFrame`). Not tried with NVIDIA |
| An app draws into a buffer that is still being read | [wlroots with Vulkan](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/43b37e34d662ca893ebaae6e813634ee216c352f) | The app gets its buffer back only once the GPU has read it, also without explicit sync. Tests: `dmabuf_release`, `explicit_sync`, `runtime/tests.rs` |

## More than one graphics card

Poise uses one card until [#180](https://github.com/meros/poise/issues/180). Where nothing else is said, the rules and tests
below are for that step, and hold with Vulkan.

| What goes wrong | Where it was seen | What holds it |
| --- | --- | --- |
| A buffer from another card is shown directly: garbage, or a refusal. A card with memory of its own shows only what lies there, and an AMD processor's graphics refuse a buffer that another driver made | [AMD with AMD](https://github.com/KDE/kwin/commit/b62feb9293cfaa7c92d2455259af1c83c015ff06), [amdgpu](https://github.com/torvalds/linux/commit/1769152ac64b0b07583f696b621624df2ca4c840) and [its rule for imports](https://github.com/torvalds/linux/blob/4282ca8931bb8199f569bb2bb46752b22b6b31f4/drivers/gpu/drm/amd/amdgpu/amdgpu_dma_buf.c#L468), [KWin](https://github.com/KDE/kwin/commit/e6a8a33f9f971d308fc3862cf67be8a9fa5c48da) | Rule: a card shows only buffers that were made on it. Its own GPU, or the processor, makes the last copy |
| A test commit passes with a buffer from another card, and the real one fails | [Intel's `xe`](https://github.com/torvalds/linux/blob/4282ca8931bb8199f569bb2bb46752b22b6b31f4/drivers/gpu/drm/xe/display/xe_display_bo.c#L98), which looks where the buffer lies only in the real commit | The rule above. A way from card to card counts as proven after a real frame |
| A buffer made on NVIDIA is taken by an AMD or Intel card, and hangs it when it is read | [NVIDIA, open](https://github.com/NVIDIA/open-gpu-kernel-modules/issues/1037) | Rule: the picture crosses in ordinary memory that both cards take in, as [KWin does](https://github.com/KDE/kwin/commit/18ae89eb02af2ad463892b2062bdc75923e72ed8), and not in a buffer of either card |
| The picture is slanted, above all at 1366 pixels wide. Both cards take a linear layout, but need other row lengths, and no driver says which | [KWin](https://github.com/KDE/kwin/commit/f5bdb3e7ea0ecd2df041f96accebb0decabf8ac5), [aquamarine](https://github.com/hyprwm/aquamarine/issues/516) | Rule: what crosses is a Vulkan buffer with its row length, never an image. A row is a multiple of 256 bytes, [as in Mesa](https://gitlab.freedesktop.org/mesa/mesa/-/blob/0a72b89a4fdcd5b4f70ecc698ba5651e66745d6a/src/vulkan/wsi/wsi_common_drm.c#L856). Test: a width of 1366 |
| A buffer whose layout has no name is read by another card as if it had that card's own | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/c6dd5e3c2ef82ddba4d1877498f594ceeffb3939), [KWin](https://github.com/KDE/kwin/commit/ea4d6f2dbdb4f8dd27b34d4da1c4d71bbf21dff2) | Rule: such a buffer never crosses |
| Old or half pictures on the second card's screen: the flip waited for the drawing and not for the copy, or the source was drawn into again too early | [Mutter](https://gitlab.gnome.org/GNOME/mutter/-/commit/118f294a480564de477bad02599a3fa5c5c46c32), [KWin](https://github.com/KDE/kwin/commit/7f53647ce209194f6864b4836999a27ebd8d0121) | Rule: each step waits for the fence of the one before, the flip for the last, and a buffer is free once its reader is done |
| Parts of old pictures stay after a copy that failed | [Mutter](https://gitlab.gnome.org/GNOME/mutter/-/commit/bd1ebcded161ff086094c853b45ebaaa57f8957d) | Rule: each buffer on the way keeps what it lacks, and only a copy that worked clears it. Test on the fake card |
| Half the refresh rate on the second card, as only the drawing was timed | [Mutter](https://gitlab.gnome.org/GNOME/mutter/-/commit/a834eb5c94552527ba4238cdecf209d3b6d421fc) | Rule: a frame's time ends with the last copy |
| A flip is reported at once, so drawing runs far above the screen's rate. A commit can wait seconds for the cable | USB adapters: [`udl` and its like](https://gitlab.freedesktop.org/xorg/xserver/-/commit/f6fef2a171366156c4c6807de7fe086f04f41b7b), [2 s for each block](https://github.com/torvalds/linux/commit/ac2c996675755c725a0065dbe3e2ebffded9080b). [niri](https://github.com/niri-wm/niri/commit/9d522ed51e75d1253793f9f5ec42b8faf36e47e7) holds them back | Rule: a flip that comes too early counts for its refresh, and no commit blocks. Test on the fake card |
| A wrong picture: the number of a framebuffer on one card is another picture on the other | [Mutter](https://gitlab.gnome.org/GNOME/mutter/-/commit/2853853c0923ee878f66f7593dfb951ca417532c), [aquamarine](https://github.com/hyprwm/aquamarine/commit/637df903925c404d2f438c2a1bc6d9d2c47145e1) | Rule: numbers of framebuffers, layers and screens stay inside their `poise_kms::Card`. Test: two fake cards with the same numbers |
| The screen stays black, as the format does not fit the card that shows | [DisplayLink, 10 bits](https://gitlab.gnome.org/GNOME/mutter/-/commit/9bc8cd8427a5aa9bf8976acaef4426ce09a08537) | Rule: the showing card's layer decides the format |
| A card without a GPU is given another card's, or one that runs on the processor | [aquamarine, three cards](https://github.com/hyprwm/aquamarine/commit/81a0ddf42fc3ac25e23adfe1b25f139e9cd0f344), [KWin](https://github.com/KDE/kwin/commit/d70f8843dc2b670f473514b3e23629529054ae32) | Rule: a render node is the card's own or none. Software never copies for a card |
| The wrong card draws: the fast one that should sleep, or one that only shows | [The card that started the computer is not always the laptop's own](https://gitlab.gnome.org/GNOME/mutter/-/commit/ecbe4a5dada65ca8c753ddb1e9ed43257a89a2e1). Newer kernels say [which one showed the start](https://github.com/torvalds/linux/commit/7df7b728c3cff1d61253c39e38e39c33bb4e7d09) | Poise goes by `boot_vga`. For #180: the user's choice, a lit built-in screen, `boot_display`, `boot_vga`, and a card with a GPU before one without |
| The screen stays black, as the card chosen at the start was not the right one, or is gone a second later | [The firmware's screen](https://github.com/niri-wm/niri/issues/4647), [a USB adapter that came first](https://github.com/DisplayLink/evdi/commit/c1163d3d19b633aaebfaa67d4b7a84c24c48ec59) | Rule: when a card comes or goes, it is chosen anew if the one that draws is gone or has no GPU |
| After a sleep or a replug, a card has another number | [niri](https://github.com/niri-wm/niri/commit/04c422e43f018cab681d52b199dc779c5fa90a52) | Rule: a setting names the place (`/dev/dri/by-path`), and is looked up again for each card that comes |
| A card is pulled: first comes news of a change, then of the removal. Its last flip never comes, and a read that waits for it never ends | [Mutter](https://gitlab.gnome.org/GNOME/mutter/-/commit/e63dfe17319d78fb89a1b2494b1879c77d6f9cae) and [its read](https://gitlab.gnome.org/GNOME/mutter/-/commit/485df9e622d4b93e510f4a23145045fceba165d0), [KWin](https://github.com/KDE/kwin/commit/8f7772da2ef1ed2881410c81708a55acd70411f2) | Rule: cards are read without waiting, and "no such device" ends all that is on its way. Test on the fake card |
| After a sleep or a console switch one card stays dark: a second open of it took the right to show | [KWin](https://github.com/KDE/kwin/commit/664b711333d0ec930cae0592827a40ee058b56dc) | Rule: only the session opens a card for showing. Any other open gives that right back at once |
| A sleeping card wakes, and everything waits for it: all cards were asked when one had news, or a Vulkan or OpenGL object lived on it | [KWin](https://github.com/KDE/kwin/commit/5384c2f8c157296a5fc941adccf38b0a92b17403), [Smithay](https://github.com/Smithay/smithay/commit/79bbed5e1199090d787115614847a79c76607181), [aquamarine](https://github.com/hyprwm/aquamarine/commit/b2f6c1a838fa33540e2b4ff593e1672c4bb12175) | Rule: news of a card asks that card only, and a card has a renderer only while it has a lit screen. Whether a screen is connected, [`/sys` says without waking it](https://github.com/torvalds/linux/blob/4282ca8931bb8199f569bb2bb46752b22b6b31f4/drivers/gpu/drm/drm_sysfs.c#L223) |
| A card that wakes reports a plug, and the answer wakes it again | [amdgpu](https://github.com/torvalds/linux/commit/4020c2280233279ea682a7f2f24b54426416d91d), [NVIDIA](https://gitlab.gnome.org/GNOME/mutter/-/commit/e75b7dff3f094f13b395369decefcaf112f66e7d) | Rule: a report without a change does nothing, and leaves the card as it was. Test on the fake card |
| A card cannot sleep while another one holds a buffer of it | [`xe`](https://github.com/torvalds/linux/blob/4282ca8931bb8199f569bb2bb46752b22b6b31f4/drivers/gpu/drm/xe/xe_dma_buf.c#L54), [amdgpu](https://github.com/torvalds/linux/commit/062ff15e30a48d14fb7d7558eba84f8dc97197f0) | The picture crosses in ordinary memory (above). An app that draws on the other card keeps it awake, as it should |
| Apps on NVIDIA stop drawing when they are told that another card could show their buffer | [KWin](https://github.com/KDE/kwin/commit/7c1fad0fd08569d26da8ddf61434d6654c964b6e) | Rule: apps hear of the card that draws and no other, also for a window on another card's screen |
| Every OpenGL app ends with `free(): invalid pointer` at its start, on any card, where NVIDIA's driver is installed | [egl-wayland2 before 1.0.3](https://github.com/NVIDIA/egl-wayland2/commit/bb913bfb4146b31c5add9880521aa073295d3137), when the default feedback has a tranche for another device number than the main one | Rule: the default feedback names one number, though a card has two. Test: `dmabuf_feedback.rs` |

## Devices

| What goes wrong | Where it was seen | What holds it |
| --- | --- | --- |
| Devices that are there at the start or after sleep are not known until the first key or movement | [Smithay](https://github.com/Smithay/smithay/commit/76118ad7796e3edc46875f44c437485996a8e39d) | libinput 1.33 wakes Poise itself. For older ones its queue is looked at before each wait. Tried by hand, no test |
| No keyboard or mouse after a console switch that was over quickly. logind takes the devices away at the switch, but says that the session is inactive only when it looks at the console later. If the session is in front again by then, it says nothing | [logind](https://github.com/systemd/systemd/blob/main/src/login/logind-seat.c): "Active session remains unchanged, resuming session devices". libseat waits for the word "inactive" | `poise-devices/src/devices.rs`: a device that libinput lost, that the kernel still has and that the seat gives out again means that the session was away. Poise then does what it does after any pause. `devices_tests.rs`, `dev/run-vkms-hosted.sh` |
| Fixes that users write as libinput plugins do nothing | [aquamarine](https://github.com/hyprwm/aquamarine/commit/726a228aa66ee39373d92093b1e2a07af6aeeb1c) loads them | `poise-devices/src/libinput/plugins.rs`, where libinput is 1.30 or newer. `dev/run-vkms-devices.sh` |
| A certain mouse or touchpad behaves oddly | [libinput's list](https://gitlab.freedesktop.org/libinput/libinput/-/tree/main/quirks) | Rule: it is fixed there, and not in Poise |

## Apps

These hurt most of those that apps bring. The protocols' own issues, from [#281](https://github.com/meros/poise/issues/281) on, have the tests.

| What goes wrong | Where it was seen | What holds it |
| --- | --- | --- |
| One request ends the session: a pool resized to 0, a subsurface placed above itself | [Smithay](https://github.com/Smithay/smithay/commit/f0bc1a0bec096bdd94a7e098f261e188fb42ec32), [Smithay](https://github.com/Smithay/smithay/commit/66ded2f19c47c6ac9f1f9ce131a66d641ef17b68) | Test: `edge_values.rs` |
| An app is thrown out for a window geometry that is empty or outside its surface | [Chromium, gtk-layer-shell](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/ed2406621a5e815e0eb5123a35af722e3cfbf72b) | What lies outside the surface does not count. Only a width or height below 1 is an error, as in wlroots. Tests: `popup_position.rs`, `shell_messages.rs` |
| An app is thrown out when it closes a popover | [GTK 4](https://github.com/Smithay/smithay/commit/ffdc374943c718644d915d22828615eb45843488) | Test: `gone_objects.rs` |
| Popups that are each other's parent make an endless loop | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/c2d20149313cd23451143f39454de3bc8851e346) | Every walk to a parent has a limit. Test: `shell_messages.rs` |
| An app draws on after the pen is lifted, as the pressure stays | [Wine, MyPaint](https://github.com/Smithay/smithay/commit/e2358a6d2c82d88dc440b8db6b6ebf1187e6f51e) | Pressure 0 comes before `up`. Tests: `touch_and_pen.rs`, `pens.rs` |
| Pen taps on menus are lost | [GTK](https://github.com/Smithay/smithay/commit/65aa86fa5236e41775c313408102a5d5c2d1e2ca) | Leaving is a frame of its own. Tests: `touch_and_pen.rs`, `pens.rs` |
| An app crashes when a pen is unplugged, or taken away by a console switch | GTK 4.24.1, with the test | No tablet is ever said to be removed: it is silent, and the same when it is back. Tests: `live_switch_gtk.rs`, `pens.rs` |
| An app that asks late for a pointer is not told that it is over it | [Smithay](https://github.com/Smithay/smithay/commit/b5b5573c1daed4548ae7e1e5039d3e1547717212) | It is told at once, and of a pen with its next movement. Tests: `pointer_rebase.rs`, `touch_and_pen.rs` |
| Keyboard focus and an input method chase each other for ever | [fcitx5](https://github.com/swaywm/sway/commit/0386b2afcb88f0ceba144c1f2bbb4b6fc6f13518) | Test with the real fcitx5: `fcitx5.rs` |
| A key stays pressed in an app, or an app hears a key come up that it never saw go down: the focus changed in between, or the virtual keyboard that held it is gone | [sway](https://github.com/swaywm/sway/commit/dfbcd1fbaa5148e537a1c29dc3cbe8ea21ee5eac) | One list of what is down, and nobody hears of what is not on it. Tests: `seat/held.rs`, `no_app_keeps_a_key` in `poise-wayland/tests/keyboard.rs` |
| An unfocused window turns the input method on | [sway](https://github.com/swaywm/sway/commit/1ab573bf54eec653123f3c6f26ae14c3fcac605a) | Only the app with the keyboard is heard. Tests: `keyboard_messages.rs`, `seat/writing.rs` |
| A menu closes when the pointer crosses the gap to its submenu | [sway](https://github.com/swaywm/sway/commit/390329ede8267c991234ee515e1d6df3b1903b1e) | Test with [#290](https://github.com/meros/poise/issues/290) |
| Scrolling does nothing in apps that know whole steps only | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/add44b3e2e4ff7ef98b16813fb3c9e1d8b398008) | Test with [#290](https://github.com/meros/poise/issues/290) |
| A serial of 0 means "none" to an app | [wlroots](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/1c604207c67f4ddd65d66d543f99c98325531e89) | Smithay's counter leaves out 0. Rule for [#281](https://github.com/meros/poise/issues/281) |

## What does not concern Poise

| Quirk of others | Why not |
| --- | --- |
| Damage of a turned screen given to the kernel in the wrong direction | A turned screen sends none |
| The backlight [stays at its highest](https://github.com/KDE/kwin/commit/f14e6d16f67b02b00b6fa01c6fef3e5c6c1736c7) after HDR | Poise reads the backlight and never sets it |
| The lowest brightness for HDR [in the wrong unit](https://gitlab.freedesktop.org/wlroots/wlroots/-/commit/f6a01b40d685ffadbcc5bda02741ca68ea76e863) | Poise sends the kernel's unit |
| The kernel [ends a real-time thread](https://gitlab.gnome.org/GNOME/mutter/-/commit/d2be0b6950104dce8a17574bf43837eb57660b3e) that waits long in a mode change | That takes a time limit, which comes with a priority from rtkit. Poise asks the kernel itself, and `poise-host` steps back before its limit |
| Cards without atomic commits | Not supported. Poise passes over such a card, and if no other works it ends and says so ([HARDWARE.md](../HARDWARE.md#support)) |

## Adding one

How the code takes it in. The first point that fits is the one to use:

1. **A rule for everybody.** Often plain good manners cover the case: "a frame sends no property of a connector".
   Then no code names a driver or an app.
2. **Ask what it can do.** Try the state with a test commit, or read what the card or the app says that it can do.
   Do not go by its name.
3. **A name, as data in one table.** The crate that owns the area has it in a file `quirks.rs`, as `poise-backend`
   does for drivers. The name becomes a value with a meaning, such as "use overlays where the config says nothing".
   That is decided once, when the card, the screen or the app appears. The rest of the code sees the value and never
   the name. `dev/check-quirks.py`, a part of `just check`, holds this.

An odd answer, such as a flip with the time 0, is corrected where it comes in. Nothing further in knows of it.

What goes into this page, in the same pull request:

- What a user sees, and on what hardware or app. A single old report without a cause is not enough.
- A link to a commit or a line that stays, and what it says in your own words. KWin, Mutter, niri and cosmic-comp
  are under the GPL: take the fact and never the code.
- A test on the fake card or with a scripted client, if there can be one. Name it here, and take the issue away
  once it is fixed. The test fails without the fix.
- What makes it go away: a version of the driver or the app, or a step of Poise. An entry goes when the code that
  it warns about is gone.
