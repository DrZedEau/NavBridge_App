# The board's firmware

`navbridge-cm4-mcu.bin` is the firmware of the NavBridge CM4 board's
microcontroller. It comes with NavBridge so that the settings page can write it
to the board, and so that the two always match.

It is a program of its own, under the GPL-2.0-only license, built from the
`firmware` folder of [NavBridge_CM4](https://github.com/DrZedEau/NavBridge_CM4)
at commit `d35fe38`, the version it says itself. That repository has its source,
its license and the same file, in `firmware/bin`.

To take another version, copy that repository's
`firmware/bin/navbridge-cm4-mcu.bin` here and change the commit above.
