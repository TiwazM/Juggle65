; A tiny PSID tune for testing the player's SID support: init sets up voice 1,
; play steps an arpeggio and counts its calls at $10F0 (16 bit).
!cpu 6502
* = $1000
init:   jmp do_init
play:   jmp do_play
do_init:
        lda #0
        sta $10f0
        sta $10f1
        ldx #$18
-       sta $d400,x
        dex
        bpl -
        lda #$0f
        sta $d418               ; volume
        lda #$09
        sta $d405               ; attack/decay
        lda #$a0
        sta $d406               ; sustain/release
        rts
do_play:
        inc $10f0
        bne +
        inc $10f1
+       lda $10f0
        and #$0f
        bne ++
        lda $10f0
        lsr
        lsr
        lsr
        lsr
        and #$03
        tax
        lda notes_lo,x
        sta $d400
        lda notes_hi,x
        sta $d401
        lda #$20                ; sawtooth, gate off
        sta $d404
        lda #$21                ; gate on
        sta $d404
++      rts
notes_lo: !byte $e1, $68, $f7, $8f
notes_hi: !byte $10, $15, $19, $21
