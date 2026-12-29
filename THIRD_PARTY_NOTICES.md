# Third-party notices

## Firmware of the NavBridge CM4 board

`firmware/navbridge-cm4-mcu.bin` is a separate program for the board's own
microcontroller, which NavBridge comes with and can write to the board. It is
under GPL-2.0-only (`firmware/LICENSE`). Its source is in the `firmware` folder
of NavBridge_CM4 at commit d35fe38a61b1cc4cfa168e6c9b02639f11f9353b.

https://github.com/DrZedEau/NavBridge_CM4

## Android Auto protocol definitions

The minimal `crates/core/src/services/android_auto/aa.proto` uses field layouts
from Open Android Auto (mrmees/open-android-auto), GPL-3.0-or-later, copyright
2024-2026 Open Android Auto contributors; based on f1x.studio/aasdk,
opencardev/crankshaft and aa-proxy/aa-proxy-rs. Definitions were checked against
the protocol research and implementation on 13 October 2026.

- https://github.com/mrmees/open-android-auto
- https://github.com/mrmees/openauto-prodigy (reference revision
  3afc5dd8bbacb5ce68e109189b18b14b251fabef)
- https://github.com/uglyoldbob/android-auto

Legacy `config_index` in AV setup field 1 is interpreted as the media codec type
following the current Open Android Auto verified schema. Supported codecs are
H.264 (3), H.265 (7) when chosen in Settings, and PCM (1). Only the implemented
channels are advertised.

## Wireless Android Auto setup

The Bluetooth service UUID, message ids, framing and the
`WifiStartRequest`/`WifiInfoResponse` field layouts in `aa.proto` and
`crates/core/src/services/android_auto/wireless.rs` follow WirelessAndroidAutoDongle
by Nisarg Jhaveri (MIT License, copyright 2023), checked on 16 October 2026. No
code was copied; the protocol facts were reimplemented. Unlike that project,
NavBridge does not use RFCOMM channel 8, which BlueZ's SIM access service holds
on Raspberry Pi OS. The `WifiConnectStatus` layout and meaning (0 when the
phone joined the hotspot) follow aa-proxy/aa-proxy-rs, checked on 16 October
2026; no code was copied.

https://github.com/nisargjhaveri/WirelessAndroidAutoDongle
https://github.com/aa-proxy/aa-proxy-rs

## CarPlay protocol facts

The MFi coprocessor's registers and timings, the iAP2 link and control session
framing, the authentication message ids, the iPhone's CarPlay USB
configuration and the iAP2 Bluetooth service UUID in
`crates/core/src/services/carplay` follow LIVI by Lasse Heitgres
(GPL-3.0-or-later), checked on 3 November 2026; so do the link's SYN values
and acknowledgement rules, the identification, Wi-Fi and CarPlay message and
parameter ids, and the Bluetooth service UUIDs, checked on 4 December 2026, as
are CarPlayStartSession's parameters and values (a link-local address, the
hotspot's MAC, an Ed25519 key in hex, mutual authentication with a 3.0
coprocessor) and the receiver's mDNS record (`_airplay._tcp` and its TXT
entries, among them the features value), and pairing's parameters (the setup
code, SRP's group, hash and padding, the HKDF salts and infos, the nonce labels,
what each side signs, and which control key reads). No code was copied; the protocol facts were reimplemented. LIVI's NOTICE adds a term under GPL section
7(b): a work containing LIVI code, modified, unmodified or translated, must
show "Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI)" in its
legal notices (such as an About screen) and its documentation. Should LIVI code
be ported, that line goes in the README and in the UI.

https://github.com/f-io/LIVI

## Menu icons

The menu's icons in `crates/ui/ui/icons`, a phone, a settings gear and a
system monitor, were supplied by the project owner and scaled down.

## Boot splash

The boot splash image, `packaging/splash.png`, was supplied by the project
owner.

## Accessory TLS identity

`crates/core/src/services/android_auto/identity.rs` contains the public Google
Automotive Link trust certificate and example accessory certificate/key from
uglyoldbob/android-auto `src/cert.rs`, licensed LGPL-3.0-or-later. The source
notice is retained in that file. The example accessory key is publicly distributed
protocol compatibility material, not a per-device private credential.

Source: https://github.com/uglyoldbob/android-auto/blob/06c68d5ea8ac4f0ef0ab3b97dc60b9665f7074cb/src/cert.rs
License: LICENSE-LGPL-3.0 (https://www.gnu.org/licenses/lgpl-3.0.html)

NavBridge's distributed source includes this reused material and modifications.
The containing application is GPL-3.0-or-later. Preserve this notice and provide
the corresponding source when distributing binaries.

## Frame-rate mapping validation

The current Open Android Auto VideoFPS mapping is 60=1 and 30=2. Original AASDK
definitions use the reverse mapping. On 13 October 2026, the same Pixel/CM5
pipeline produced up to roughly 30 frontend updates/s with value 2 and
52-56 frontend updates/s with value 1, confirming the current mapping for the
tested phone. Values are covered by a serialized service-discovery regression
test. Other phone models have not yet been tested.

https://github.com/mrmees/open-android-auto/blob/main/oaa/video/VideoFPSEnum.proto
https://github.com/f1xpl/aasdk/blob/master/aasdk_proto/VideoFPSEnum.proto
