; =============================================================================
; JUGGLE65 - player for Juggle65 lossless video streams on a stock MEGA65
;
; MIT licence (see LICENSE); the assembled players may be shared with no
; conditions (see Licence in README.md).
;
;   acme -f cbm -o juggle65.prg [-DBENCH=1] [-DVERIFY=1] [-DTHROTTLE=n] [-DCODEBOOK=1] juggle65.asm
;
; CODEBOOK=1 builds the player for the codebook codec (format version 3): the
; same streaming, sound and exit, with the codebook decoder in place of the
; lossless op decoder.
;
; The file name it opens is the zero-terminated string at `fname` (patched by
; juggle65.py).  The video file must sit in the SD card directory Hyppo is in
; (normally the root, or the folder the current D81 was mounted from).
;
; How it works
;   * Hyppo DOS finds and opens the file once.  The player then reads the
;     partition table and FAT itself and turns the file into a list of
;     contiguous sector runs ("extents").  From then on it reads sectors
;     directly with the SD controller, in the background: issue a read, keep
;     decoding, copy the 512 bytes out with one DMA job when the controller
;     is idle again, issue the next read.
;   * Sectors land in a 128 KB ring in banks 2-3 (ROM area, write-enabled).
;     When the ring is full, further sectors wait in a 7 MB buffer in attic
;     RAM and are pumped into the ring as it frees up, so a card slower than
;     the stream's peaks still keeps up once a few seconds are buffered.
;   * The stream is a sequence of chunks.  Video chunks hold ops that the CPU
;     parses and the DMAgic executes: fills, copies from the ring (literals),
;     copies from the other frame buffer (unchanged or moved runs), masked
;     copies (sparse changes) and copies within the frame.
;   * Two 64000-byte FCM frame buffers (banks 4 and 5), two screen maps
;     (bank 1); a flip is one register write in the raster interrupt.
;     Palettes go to the hidden palette bank and switch with the flip.
;   * Timing: the vblank is the master clock (the MEGA65's pixel clock and CPU
;     clock come from one PLL, so it is exact).  Audio DMA runs from a ring
;     in bank 1.  If a frame is late, the clock and the audio pause together.
; =============================================================================
!cpu m65

!ifndef BENCH    { BENCH = 0 }      ; record per-frame timings in attic RAM
!ifndef VERIFY   { VERIFY = 0 }     ; check per-frame checksums
!ifndef THROTTLE { THROTTLE = 0 }   ; emulate an SD card: 1/8 raster lines per sector (Xemu)
!ifndef SDBENCH  { SDBENCH = 0 }    ; only stream the file: measure the SD path
!ifndef NOLOOP   { NOLOOP = BENCH | VERIFY }
!ifndef ADPBENCH { ADPBENCH = 0 }   ; time the ADPCM decoder (adb_* counters)
!ifndef CODEBOOK { CODEBOOK = 0 }   ; the codebook codec's player
!ifndef UNIVERSAL { UNIVERSAL = 0 } ; a player image for the menu (player/menu.asm)
!ifndef PROBE_N  { PROBE_N = 64 }
!ifndef PROBE_K  { PROBE_K = 1000 }

; ------------------------------------------------------------------ memory map
; bank 0  $0100 stack, $2001-$41FF player, $4200 BASIC's machine state,
;         $4300 BASIC's palettes 0-1, $4900-$4EFF ADPCM decoder,
;         $4F00 Hyppo transfer page (setup only), $5000-$57FF extents,
;         $5800 header copy, $5900 partition table copy, $5A00-$5D87 ADPCM
;         tables and buffers, $5E00 DMA jobs, $5F00 base page.
;         Free for a SID tune: $0400-$1FFF, $6000-$CFFF, $E000-$FFF9
;         (codebook builds: not $A000-$AFFF, which holds CB_D, CB_S, CB_IN,
;         CB_OUT and the decoder's variables).
; attic $8000000 bench records (up to $80BFFFF), $80C0000-$80FFFFF what
;       playback overwrites (ROM, bank 1, colour RAM, bank 0 outside the
;       player), put back for the return to BASIC; $8100000-$87FFFFF stream
;       buffer (7 MB)
; bank 1  $10000 screen map A, $10800 screen map B, $12000 left/mono audio
;         ring, $18000 right audio ring
; bank 2-3  stream ring        bank 4  frame buffer A    bank 5  frame buffer B
XFER        = $4f00
SV          = $4200         ; BASIC's machine state (see save_state)
SVPAL       = $4300         ; BASIC's palette banks 0 and 1 (2 x 768 bytes)
SV_BANK     = $0c           ; attic $80C0000-: the saved memory (xfer_tab)
CB_D        = $a000         ; codebook builds: detailed patterns, byte k of entry e at CB_D + k*256 + e
CB_S        = $a400         ; ... smooth patterns, likewise
CB_IN       = $a800         ; ... a staged CH_UNITS chunk (at most 1 KB)
CB_OUT      = $ac00         ; ... up to 8 decoded units on their way to the back buffer
CB_VARS     = $ad00
cb_left     = CB_VARS+0     ; 1  units left in this coded run
cb_mode     = CB_VARS+1     ; 1  this unit's half modes
cb_mask     = CB_VARS+2     ; 1  codebook update mask
cb_n        = CB_VARS+3     ; 1  run length - 1
cb_cnt      = CB_VARS+4     ; 2  run length in bytes
cb_dst      = CB_VARS+6     ; 2  back buffer offset of the first staged unit
ADP_CODE    = $4900         ; ADPCM decoder code (to $4EFF)
ADP_DLO     = $5a00         ; ADPCM steps, low bytes: index shift*16 + code
ADP_DHI     = $5b00         ; ... high bytes
ADP_OUT     = $5c00         ; one decoded piece: 16 blocks of 8 16-bit samples
ADP_IN      = $5d00         ; one compressed piece: 16 blocks of 5 bytes
ADP_ST      = $5d50         ; s1, s2 of the left (+0) and right (+4) channel
ad_in       = $5d58         ; 2  compressed bytes per channel in this chunk
ad_left     = $5d5a         ; 2  ... still to decode
ad_pos      = $5d5c         ; 2  ring write offset of this channel
ad_end      = $5d5e         ; 2  the left channel's, for awp
ad_len      = $5d60         ; 1  bytes in this piece
ad_ch       = $5d61         ; 1
ad_base     = $5d62         ; 1  ring page: >AUD_L or >AUD_R
ad_room     = $5d63         ; 1
ad_rest     = $5d64         ; 1
adb_slot    = $5d66         ; 1  (ADPBENCH)
adb_t1      = $5d68         ; 2
adb         = $5d70         ; 24 three timing slots (see adb_start)
EXTENTS     = $5000
MAX_EXT     = 255
HDR         = $5800
PTAB        = $5900
JOBS        = $5e00
BP          = $5f00

RING_BANK   = $02           ; $20000-$3FFFF
FB_A        = $04
FB_B        = $05
AUD_L       = $2000         ; in bank 1
AUD_R       = $8000
AUD_BYTES   = $6000
ATTIC_MB    = $81           ; attic stream buffer: $8100000-$87FFFFF
ATTIC_BLKS  = 112           ; its size in 64 KB blocks (7 MB)
ATTIC_PAGES = ATTIC_BLKS * 256
PUMP_PAGES  = 4             ; attic -> ring: at most 1 KB per step (~420 us)
PUMP_INFL   = 1             ; ... 256 bytes (1.6 raster lines) while a read is in flight,
PUMP_WINDOW = 6             ; ... started in its first 6 lines (R6: a read takes ~9)

; chunk types
CH_VIDEO    = $01
CH_AUDIO    = $02
CH_PALETTE  = $03
CH_FRAME    = $04
CH_SID      = $05
CH_CBOOK    = $06           ; codebook builds
CH_UNITS    = $07
CH_END      = $ff

; header fields
H_FLAGS     = HDR+$05
H_FRAMES    = HDR+$0a
H_FREQ      = HDR+$12
H_STREAM    = HDR+$17
H_PREROLL   = HDR+$1b
H_SIDLOAD   = HDR+$21
H_SIDINIT   = HDR+$23
H_SIDPLAY   = HDR+$25
H_SIDSONG   = HDR+$27
H_SIDSPEED  = HDR+$28
H_CLKQ      = HDR+$43
H_CLKR      = HDR+$47
H_CLKN      = HDR+$49
F_AUDIO     = $01
F_STEREO    = $02
F_AUDIO16   = $04
F_SID       = $08
F_CHECKSUM  = $10
F_NTSC      = $20
F_PAL       = $40
F_ADPCM     = $80

; DMA job templates: 21 bytes each, same layout, in page JOBS
J_SRCMB     = 2
J_DSTMB     = 4
J_TVAL      = 6
J_TEN       = 7
J_CMD       = 9
J_CNT       = 10
J_SRC       = 12
J_DST       = 15
JT_COPY     = 0             ; chip RAM -> chip RAM
JT_FILL     = 21
JT_MASK     = 42            ; copy with transparency
JT_SD       = 63            ; SD sector buffer -> ring
JT_IO       = 84            ; ring -> I/O (palette)
JT_ATTIC    = 105           ; base page -> attic RAM (bench records)
JT_CLR      = 126           ; fills from setup code
JT_SDA      = 147           ; SD sector buffer -> attic buffer
JT_PUMP     = 168           ; attic buffer -> ring
JT_XFER     = 189           ; machine state <-> attic (xfer)
JT_ADP      = 210           ; decoded ADPCM piece -> audio ring

; ------------------------------------------------------------ base page ($5F00)
rp          = $00   ; 4  stream ring read pointer (28-bit flat)
cur         = $04   ; 2  cursor in the frame being decoded
bk          = $06   ; 1  bank of the back buffer
fr          = $07   ; 1  bank of the front buffer
n           = $08   ; 2  op length
dn          = $0a   ; 2  DMA count
tmp         = $0c   ; 4
tmp2        = $10   ; 4
written     = $14   ; 4  stream bytes that have reached the ring (a multiple of 512)
cstart      = $18   ; 4  stream offset of the current chunk (all before is free)
clen        = $1c   ; 2  current chunk body length
ctype       = $1e   ; 1
sd_act      = $1f   ; 1  bit 7: the reader has something to do
sd_pend     = $20   ; 1  bit 7: a read is in flight
wp          = $21   ; 3  ring write address (lo, hi, bank)
ext_ptr     = $24   ; 2  current extent entry
ext_sec     = $26   ; 4  next sector to read
ext_left    = $2a   ; 4  sectors left in this extent
file_left   = $2e   ; 4  stream sectors still to read
frame_ready = $32   ; 1  a decoded frame waits for its flip
playing     = $33   ; 1  bit 7: the vblank clock runs
pal_pend    = $34   ; 1  a new palette waits in the hidden bank
pal_bank    = $35   ; 1  palette bank on display (0/1)
clock       = $36   ; 4  CPU cycles since the first flip (vblank granular)
due         = $3a   ; 4  when the next frame is due
due_frac    = $3e   ; 2
aud_on      = $40   ; 1  bit 7: stream has audio
aud_run     = $41   ; 1  bit 7: audio started, bit 6: paused
stalls      = $42   ; 2  vblanks on which a due frame was not ready
vbl         = $44   ; 2  vblank counter
shown       = $46   ; 2  frames flipped to the screen
frame_no    = $48   ; 2  frames decoded
awp         = $4a   ; 2  audio ring write offset
achunk      = $4c   ; 2  bytes per audio channel in this chunk
sid_dst     = $4e   ; 2
flip_scr    = $50   ; 1  screen map high byte for the ready frame
vb_cyc      = $51   ; 4  CPU cycles per vblank
clk_q       = $55   ; 4
clk_r       = $59   ; 2
clk_n       = $5b   ; 2
sid_on      = $5d   ; 1
errcode     = $5e   ; 1
sd_t0       = $5f   ; 2  raster line at which the read was issued
awritten    = $61   ; 4  stream bytes read from the card; [written, awritten) is in the attic
aw_blk      = $65   ; 1  attic 64 KB block of offset awritten
ar_blk      = $66   ; 1  attic 64 KB block of offset written
plen        = $67   ; 1  pump: pages to move
apg         = $68   ; 2  pages waiting in the attic buffer
pidle       = $6a   ; 1  bit 7: the reader runs from a wait loop (pump freely)
pchk        = $6f   ; 1  bit 7: while decoding, see about pumping during this read
digits      = $d0   ; 10 print_dec (shares b_rec: only used on the final screens)
b_ptr       = $6b   ; 4  bench: attic pointer
sectors     = $71   ; 4  sectors read
csum1       = $75   ; 4
csum2       = $79   ; 4
bad         = $7d   ; 2  checksum mismatches
first_bad   = $7f   ; 2
ptr         = $81   ; 4  general 32-bit pointer
lba         = $85   ; 4
part_lba    = $89   ; 4
data_lba    = $8d   ; 4
fat_lba     = $91   ; 4
spc_shift   = $95   ; 1
spc         = $96   ; 1
clus        = $97   ; 4
need        = $9b   ; 4
have        = $9f   ; 4
fat_cached  = $a3   ; 4
file_lba0   = $a7   ; 4
nfats       = $ab   ; 1
fd          = $ac   ; 1
ext_n       = $ad   ; 1
stereo      = $ae   ; 1
aud_freq    = $af   ; 3
done        = $b2   ; 1  $A5 when a bench/verify run has finished
part_end    = $b3   ; 4
itmp        = $b7   ; 4  interrupt-only scratch
ctrl_val    = $bb   ; 1  audio control register value
cnt         = $bc   ; 2
quit        = $be   ; 1
tov         = $c0   ; 3  timeout counter
rtmp        = $c3   ; 2  ring_copy scratch
stmp        = $c5   ; 2  sd_service scratch
pidx        = $c9   ; 1  partition table offset
bufsel      = $ca   ; 1  original $D689 bit 7
retries     = $cb   ; 1
arem        = $cc   ; 2  audio chunk bytes left (per channel)
ipal        = $ce   ; 1  interrupt scratch for the palette switch
inp         = $c7   ; 2  ADPCM: = ADP_IN, for lda (inp),z
ad_sh       = $70   ; 1  ADPCM: shift of this block, x 16
ad_cb       = $bf   ; 1  ADPCM: the code byte
ad_zend     = $cf   ; 1  ADPCM: Z at the end of this block
ad_p        = tmp   ; 2  ADPCM: the newer of the two previous samples ...
ad_q        = tmp+2 ; 2  ... and the older (the roles swap every sample)
ad_t        = tmp2  ; 2  ADPCM scratch
ad_u        = tmp2+2 ; 2
ad_w        = n     ; 2  ADPCM: s1 + step
zero_jobs   = $e2   ; 1  bench: DMA jobs started with count 0
zero_tmpl   = $e3   ; 1
b_rec       = $d0   ; 16 bench record: CIA at start, CIA at ready, vbl, shown, stalls, sectors, data-wait polls
in_frame    = $e4   ; 1
calib       = $e5   ; 2  bench: CPU loop iterations per vblank
nlines      = $f8   ; 2  raster lines per frame (312 PAL, 263 NTSC)
sdb_v0      = $fa   ; 2  SD bench: vblank at the start
sdb_vbl     = $fc   ; 2  SD bench: vblanks taken
sdb_kbs     = $e0   ; 2  SD bench: KB/s
dmaspd      = $e7   ; 16 bench: DMA speed probes
aspd        = $fe   ; 2  bench: CIA ticks for 64000 bytes attic -> chip
PROBES      = JOBS+$f0      ; 8  bench, CIA ticks: 64000 B chip->attic, 125 SD->attic, 125 SD->ring, 32 pump jobs

; ------------------------------------------------------------------ macros
!macro HYPPO .trap {
    lda #.trap
    sta $d640
    clv
}

; next stream byte -> A
!macro GETB {
    lda [rp],z
    inw rp
    bne +
    jsr rp_bank
+
}

; run the reader (SD controller and attic pump) if it has work
!macro SDPOLL {
    bit sd_act
    bpl +
    jsr sd_service
+
}

; A <- low byte, X <- high byte of CIA 2 timer A (counts down, ~1 MHz)
!macro TICKS {
-   ldx $dd05
    lda $dd04
    cpx $dd05
    bne -
}

; =============================================================================
* = $2001
    !word .bend, 10
    !byte $fe, $02          ; BANK
    !pet " 0:"
    !byte $9e               ; SYS
!if UNIVERSAL {
    !pet " $6000"           ; the menu (RUN after quitting it opens it again)
} else {
    !pet " $2020"
}
    !byte 0
.bend:
    !word 0
    !fill $2020 - *, 0

entry:
    sei
    cld
    tsx                     ; BASIC's stack: the way back
    stx sv_sp
    tsy
    sty sv_sph
    lda #0
    tab
    lda #$47                ; MEGA65 I/O personality
    sta $d02f
    lda #$53
    sta $d02f
    jsr save_state
    lda #65                 ; 40.5 MHz
    sta $00
    lda #>BP
    tab
    ldz #0
    ldx #0
    lda #0
-   sta $00,x               ; clear the base page
    inx
    bne -
    lda $d689
    and #$80
    sta bufsel
    lda #$01                ; colour RAM off $DC00 so the sector buffer maps at $DE00
    trb $d030

    jsr locate_file         ; Hyppo + partition table + FAT -> extents
    bcs +
    jmp setup_error
+   jmp takeover

; =============================================================================
; Phase A: find the file.  BASIC and the KERNAL are still intact here, so a
; failure prints a message and returns to BASIC.
; =============================================================================
!zone locate
locate_file:
    ldx #0
-   lda fname,x
    sta XFER,x
    beq +
    inx
    cpx #63
    bne -
+   ldy #>XFER
    +HYPPO $2e              ; setname
    bcs +
    lda #1
    jmp .fail
+   +HYPPO $34              ; findfile
    bcs +
    lda #2
    jmp .fail
+   +HYPPO $18              ; openfile
    bcs +
    lda #3
    jmp .fail
+   sta fd
    +HYPPO $1a              ; readfile: the file's first sector
    bcs +
    lda #3
    jmp .fail
+   ldx #3                  ; the controller still holds its sector number
-   lda $d681,x
    sta file_lba0,x
    dex
    bpl -
    lda #$80                ; sector buffer select = SD card
    tsb $d689
    lda #$81                ; map the buffer at $DE00
    sta $d680
    ldx #0
-   lda $de00,x
    sta HDR,x
    inx
    bpl -
    ldx fd
    +HYPPO $20              ; closefile
    ; header sanity
    ldx #3
-   lda HDR,x
    cmp magic,x
    bne .badhdr
    dex
    bpl -
!if CODEBOOK {
    lda HDR+4               ; version 3, codec 1: the codebook codec
    cmp #3
    bne .badhdr
    lda HDR+$4b
    cmp #1
    beq +
} else {
    lda HDR+4
    cmp #1
    beq +
    cmp #2                  ; version 2: ADPCM sound
    beq +
}
.badhdr:
    lda #4
    jmp .fail
+   ; file sectors to map: (512 + stream_len + 511) / 512
    lda H_STREAM
    clc
    adc #$ff
    sta need
    lda H_STREAM+1
    adc #$03                ; + $3FF
    sta need+1
    lda H_STREAM+2
    adc #0
    sta need+2
    lda H_STREAM+3
    adc #0
    sta need+3
    ldx #9                  ; / 512
-   lsr need+3
    ror need+2
    ror need+1
    ror need
    dex
    bne -
    jsr find_partition
    bcs +
    lda #5
    jmp .fail
+   jsr build_extents
    bcs +
    jmp .fail               ; A = code
+   lda #$82                ; unmap the sector buffer
    sta $d680
    sec
    rts
.fail:
    sta errcode
    lda #$82
    sta $d680
    clc
    rts

; --- which FAT32 partition holds file_lba0, and which cluster is it?
!zone part
find_partition:
    lda #0
    sta lba
    sta lba+1
    sta lba+2
    sta lba+3
    jsr sd_read_sync
    bcc .no
    lda $dffe
    cmp #$55
    bne .no
    lda $dfff
    cmp #$aa
    bne .no
    ldx #63                 ; keep the partition table
-   lda $dfbe,x
    sta PTAB,x
    dex
    bpl -
    lda #0
    sta pidx
.next:
    ldx pidx
    lda PTAB+4,x
    cmp #$0b
    beq .fat
    cmp #$0c
    beq .fat
.skip:
    lda pidx
    clc
    adc #16
    sta pidx
    cmp #64
    bne .next
.no:
    clc
    rts
.fat:
    ldy #0
-   lda PTAB+8,x
    sta BP+part_lba,y
    sta BP+lba,y
    lda PTAB+12,x
    sta BP+part_end,y
    inx
    iny
    cpy #4
    bne -
    clc                     ; part_end = start + size
    lda part_end
    adc part_lba
    sta part_end
    lda part_end+1
    adc part_lba+1
    sta part_end+1
    lda part_end+2
    adc part_lba+2
    sta part_end+2
    lda part_end+3
    adc part_lba+3
    sta part_end+3
    jsr sd_read_sync        ; the volume boot record
    bcc .skip
    lda $de0b               ; 512 bytes a sector
    bne .skip
    lda $de0c
    cmp #2
    bne .skip
    lda $de0d
    sta spc
    beq .skip
    ldy #0                  ; log2(spc)
-   lsr
    bcs +
    iny
    bra -
+   bne .skip               ; not a power of two
    sty spc_shift
    lda $de10
    sta nfats
    ; fat_lba = part_lba + reserved
    clc
    lda part_lba
    adc $de0e
    sta fat_lba
    lda part_lba+1
    adc $de0f
    sta fat_lba+1
    lda part_lba+2
    adc #0
    sta fat_lba+2
    lda part_lba+3
    adc #0
    sta fat_lba+3
    ; data_lba = fat_lba + nfats * fat size
    ldx #3
-   lda $de24,x
    sta tmp2,x
    dex
    bpl -
    ldq fat_lba
    stq data_lba
    lda nfats
    beq .skip2
    sta cnt
-   clc
    ldq data_lba
    adcq tmp2
    stq data_lba
    dec cnt
    bne -
    ldz #0
    ; inside this partition's data area?
    ldq file_lba0
    sec
    sbcq data_lba
    bcc .skip2              ; before the data area
    stq tmp
    ldq file_lba0
    sec
    sbcq part_end
    bcs .skip2              ; past the partition
    ldz #0
    lda spc                 ; on a cluster boundary?
    dec
    and tmp
    bne .skip2
    ldx spc_shift           ; cluster = (lba0 - data) >> shift + 2
    beq +
-   lsr tmp+3
    ror tmp+2
    ror tmp+1
    ror tmp
    dex
    bne -
+   clc
    lda tmp
    adc #2
    sta clus
    lda tmp+1
    adc #0
    sta clus+1
    lda tmp+2
    adc #0
    sta clus+2
    lda tmp+3
    adc #0
    sta clus+3
    sec
    rts
.skip2:
    ldz #0
    jmp .skip

; --- follow the FAT chain from clus, building extents for `need` sectors
!zone extents
build_extents:
    lda #0
    sta ext_n
    sta have
    sta have+1
    sta have+2
    sta have+3
    lda #$ff
    sta fat_cached+3
    lda #<EXTENTS
    sta ext_ptr
    lda #>EXTENTS
    sta ext_ptr+1
.loop:
    ; tmp = data_lba + (clus - 2) << shift
    sec
    lda clus
    sbc #2
    sta tmp
    lda clus+1
    sbc #0
    sta tmp+1
    lda clus+2
    sbc #0
    sta tmp+2
    lda clus+3
    sbc #0
    sta tmp+3
    ldx spc_shift
    beq +
-   asl tmp
    rol tmp+1
    rol tmp+2
    rol tmp+3
    dex
    bne -
+   clc
    ldq tmp
    adcq data_lba
    stq tmp
    ldz #0
    ; continues the last extent?
    lda ext_n
    beq .new
    ldy #0                  ; tmp2 = start + count of the last extent
    clc
    lda (ext_ptr),y
    ldy #4
    adc (ext_ptr),y
    sta tmp2
    ldy #1
    lda (ext_ptr),y
    ldy #5
    adc (ext_ptr),y
    sta tmp2+1
    ldy #2
    lda (ext_ptr),y
    ldy #6
    adc (ext_ptr),y
    sta tmp2+2
    ldy #3
    lda (ext_ptr),y
    ldy #7
    adc (ext_ptr),y
    sta tmp2+3
    ldx #3
-   lda tmp,x
    cmp tmp2,x
    bne .newext
    dex
    bpl -
    ; extend: count += spc
    ldy #4
    clc
    lda (ext_ptr),y
    adc spc
    sta (ext_ptr),y
    iny
    lda (ext_ptr),y
    adc #0
    sta (ext_ptr),y
    iny
    lda (ext_ptr),y
    adc #0
    sta (ext_ptr),y
    iny
    lda (ext_ptr),y
    adc #0
    sta (ext_ptr),y
    bra .counted
.newext:
    lda ext_n
    cmp #MAX_EXT
    bcc +
    lda #6                  ; too fragmented
    clc
    rts
+   clc
    lda ext_ptr
    adc #8
    sta ext_ptr
    lda ext_ptr+1
    adc #0
    sta ext_ptr+1
.new:
    inc ext_n
    ldy #0
-   lda BP+tmp,y
    sta (ext_ptr),y
    iny
    cpy #4
    bne -
    lda spc
    sta (ext_ptr),y
    lda #0
    iny
    sta (ext_ptr),y
    iny
    sta (ext_ptr),y
    iny
    sta (ext_ptr),y
.counted:
    clc
    lda have
    adc spc
    sta have
    lda have+1
    adc #0
    sta have+1
    lda have+2
    adc #0
    sta have+2
    lda have+3
    adc #0
    sta have+3
    ldq have                ; have >= need?
    sec
    sbcq need
    ldz #0
    bcc .more
    sec
    rts
.more:
    ; FAT sector = fat_lba + clus >> 7, entry = (clus & 127) * 4
    ldq clus
    stq lba
    ldz #0
    ldx #7
-   lsr lba+3
    ror lba+2
    ror lba+1
    ror lba
    dex
    bne -
    clc
    ldq lba
    adcq fat_lba
    stq lba
    ldz #0
    ldx #3
-   lda lba,x
    cmp fat_cached,x
    bne .read
    dex
    bpl -
    bra .cached
.read:
    jsr sd_read_sync
    bcs +
    lda #7
    clc
    rts
+   ldq lba
    stq fat_cached
    ldz #0
.cached:
    lda clus
    and #$7f
    asl
    asl
    tax
    bcs .hi
    lda $de00,x
    sta clus
    lda $de01,x
    sta clus+1
    lda $de02,x
    sta clus+2
    lda $de03,x
    and #$0f
    sta clus+3
    bra .got
.hi:
    lda $df00,x
    sta clus
    lda $df01,x
    sta clus+1
    lda $df02,x
    sta clus+2
    lda $df03,x
    and #$0f
    sta clus+3
.got:
    ; end of chain before the file's end, or a bad cluster?
    lda clus+3
    cmp #$0f
    bne +
    lda clus+2
    cmp #$ff
    bne +
    lda clus+1
    cmp #$ff
    bne +
    lda clus
    cmp #$f7
    bcc +
    lda #8
    clc
    rts
+   lda clus+3
    ora clus+2
    ora clus+1
    bne +
    lda clus
    cmp #2
    bcs +
    lda #8
    clc
    rts
+   jmp .loop

; --- read sector `lba` and wait; the buffer is mapped at $DE00.  C set = ok
!zone sdsync
sd_read_sync:
    jsr sd_wait
    bcc .out
    ldx #3
-   lda lba,x
    sta $d681,x
    dex
    bpl -
    lda #$02
    sta $d680
    jsr sd_wait
    bcc .out
    lda $d680
    and #$40
    bne .err
    lda #$80                ; SD buffer selected and mapped at $DE00 (Hyppo
    tsb $d689               ; calls may have changed either)
    lda #$81
    sta $d680
    sec
.out:
    rts
.err:
    clc
    rts

sd_wait:                    ; wait until the controller is idle; C clear on timeout
    lda #0
    sta tov
    sta tov+1
    lda #$e0
    sta tov+2
-   lda $d680
    and #$03
    beq +
    inc tov
    bne -
    inc tov+1
    bne -
    inc tov+2
    bne -
    clc
    rts
+   sec
    rts

; --- setup failure: message through the KERNAL, back to BASIC
!zone seterr
setup_error:
    lda #$80
    trb $d689
    lda bufsel
    tsb $d689
    lda #$01
    tsb $d030
    lda #0
    tab
print_error:                ; B = 0 and the KERNAL mapped (BASIC's SYS map)
    ldz #0
!if UNIVERSAL {             ; the menu shows BP+errcode itself
    cli
    rts
}
    ldx #0
-   lda errmsg_head,x
    beq +
    jsr $ffd2
    inx
    bne -
+   lda BP+errcode
    asl
    tay
    lda errmsgs,y
    sta .m+1
    lda errmsgs+1,y
    sta .m+2
    ldx #0
.m: lda $ffff,x
    beq +
    jsr $ffd2
    inx
    bne .m
+   lda #13
    jsr $ffd2
    cli
    rts

; =============================================================================
; Phase B: take over the machine
; =============================================================================
!zone takeover
takeover:
    lda #0
    tab
    lda #0                  ; no MAP, all RAM in bank 0 except I/O
    tax
    tay
    taz
    map
    eom
    lda #$35
    sta $01
    lda #$04                ; no C65 ROMs mapped; colours 0-15 from the palette
    sta $d030               ; RAM, not the fixed ROM colours (VIC-III PAL bit)
-   lda $d610               ; forget keys typed before the start
    beq +
    sta $d610
    bra -
+   lda #0                  ; DMA lists live in page JOBS of bank 0
    sta $d702
    sta $d704
    lda #>JOBS
    sta $d701
    lda #1
    tsb $d703               ; F018B
    jsr save_memory         ; what playback will overwrite -> attic RAM
    lda #$02                ; write-enable banks 2-3 (the C65 ROM area)
    sta $d641
    clv
    lda #>BP
    tab
    ldz #0
    lda #<irq
    sta $fffe
    lda #>irq
    sta $ffff
    lda #<nmi
    sta $fffa
    lda #>nmi
    sta $fffb
    lda #$7f                ; CIA interrupts off
    sta $dc0d
    sta $dd0d
    lda $dc0d
    lda $dd0d
    lda #0
    sta $d01a
    lda #$ff
    sta $d019
    lda #$ff                ; CIA 2 timer A: free-running tick counter
    sta $dd04
    sta $dd05
    lda #$11
    sta $dd0e
    lda #0                  ; DMA lists again (a Hyppo trap may have moved them)
    sta $d702
    sta $d704
    lda #>JOBS
    sta $d701
    lda $d710               ; no badline emulation
    and #$fe
    sta $d710

    ; display standard
    lda H_FLAGS
    and #F_NTSC
    beq +
    lda #$80
    tsb $d06f
+   lda H_FLAGS
    and #F_PAL
    beq +
    lda #$80
    trb $d06f
+   lda #<312
    ldx #>312
    bit $d06f
    bpl +
    lda #<263
    ldx #>263
+   sta nlines
    stx nlines+1
    ldx #3                  ; cycles per vblank
    bit $d06f
    bmi +
-   lda vb_pal,x
    sta vb_cyc,x
    dex
    bpl -
    bra ++
+
-   lda vb_ntsc,x
    sta vb_cyc,x
    dex
    bpl -
++
    ldx #7                  ; frame period from the header
-   lda H_CLKQ,x
    sta clk_q,x
    dex
    bpl -
!if SDBENCH {
    jmp sd_bench
}
    jsr video_init
    jsr clear_buffers
!if BENCH {
    jsr dma_speed
}
    jsr audio_init
    jmp play

; =============================================================================
; video
; =============================================================================
!zone video
video_init:
    lda #0
    sta $d015               ; no sprites
    sta $d020
    sta $d021
    lda #$80                ; hot registers on while the VIC-II/III ones change
    tsb $d05d
    lda #$1b
    sta $d011
    lda #$c8
    sta $d016
    lda #$40                ; 40 columns, 200 lines, FAST, no VIC-III attributes
    sta $d031
    lda #$80                ; now freeze the VIC-IV registers
    trb $d05d
    lda $d054               ; CHR16 + full-colour chars + VFAST, keeping the
    and #$28                ; user's CRT emulation (PALEMU, bit 5) and
    ora #$47                ; smoothing (SMTH, bit 3)
    sta $d054
    lda #80                 ; 80 bytes of screen map a row
    sta $d058
    lda #0
    sta $d059
    lda #40
    sta $d05e
    lda #0
    sta $d063
    sta $d060               ; screen map A at $10000
    sta $d061
    lda #1
    sta $d062
    lda #0
    sta $d064               ; colour RAM offset 0
    sta $d065
    lda #%01000000          ; edit palette bank 1, show bank 0
    sta $d070
    sta pal_bank            ; (0)
    lda #0
    sta pal_bank
    ; screen maps: cell (row, col) -> tile $1000 + col*25 + row (A), +$400 (B)
    lda #$00
    sta ptr
    sta ptr+1
    lda #$01
    sta ptr+2
    lda #0
    sta ptr+3
    lda #0
    sta tmp                 ; row
.row:
    ldz #0
    lda #0
    sta tmp+1               ; col
.col:
    ; tile = $1000 + col*25 + row
    lda tmp+1
    sta $d770               ; hardware multiplier: col * 25
    lda #0
    sta $d771
    sta $d772
    sta $d773
    lda #25
    sta $d774
    lda #0
    sta $d775
    sta $d776
    sta $d777
    clc
    lda $d778
    adc tmp
    sta tmp2
    lda $d779
    adc #$10
    sta tmp2+1
    lda tmp2
    sta [ptr],z
    sta tmp2+2
    inz
    lda tmp2+1
    sta [ptr],z
    dez
    lda ptr+1               ; same cell in map B, tile + $400
    pha
    ora #$08
    sta ptr+1
    lda tmp2+2
    sta [ptr],z
    inz
    lda tmp2+1
    clc
    adc #4
    sta [ptr],z
    pla
    sta ptr+1
    inz
    inc tmp+1
    lda tmp+1
    cmp #40
    bne .col
    clc                     ; next row: ptr += 80
    lda ptr
    adc #80
    sta ptr
    lda ptr+1
    adc #0
    sta ptr+1
    inc tmp
    lda tmp
    cmp #25
    bne .row
    ldz #0
    ; colour RAM ($FF80000): byte 0 = 0, byte 1 = $FF (pixel $FF shows colour $FF)
    lda #$00
    sta ptr
    sta ptr+1
    lda #$f8
    sta ptr+2
    lda #$0f
    sta ptr+3
    ldx #0
    lda #<1000
    sta cnt
    lda #>1000
    sta cnt+1
-   lda #0
    sta [ptr],z
    inz
    lda #$ff
    sta [ptr],z
    inz
    bne +
    inc ptr+1
+   dew cnt
    bne -
    ldz #0
    rts

clear_buffers:
    ldx #JT_CLR
    lda #3                  ; fill
    sta JOBS+J_CMD,x
    lda #<64000
    sta JOBS+J_CNT,x
    lda #>64000
    sta JOBS+J_CNT+1,x
    lda #0
    sta JOBS+J_SRC,x        ; fill value
    sta JOBS+J_DST,x
    sta JOBS+J_DST+1,x
    lda #FB_A
    sta JOBS+J_DST+2,x
    lda #JT_CLR
    sta $d705
    ldx #JT_CLR
    lda #FB_B
    sta JOBS+J_DST+2,x
    lda #JT_CLR
    sta $d705
    rts

; =============================================================================
; audio
; =============================================================================
!zone audio
audio_init:
    lda #0
    sta aud_adp
    sta sync_on
    sta $d720
    sta $d730
    sta $d740
    sta $d750
    lda H_FLAGS
    and #F_AUDIO
    bne +
    rts
+   lda #$80
    sta aud_on
    lda H_FLAGS
    and #F_STEREO
    sta stereo
    lda H_FLAGS
    and #F_ADPCM
    sta aud_adp
    ldx #7                  ; ADPCM channels start from silence
    lda #0
-   sta ADP_ST,x
    dex
    bpl -
    lda H_FREQ
    sta aud_freq
    lda H_FREQ+1
    sta aud_freq+1
    lda H_FREQ+2
    sta aud_freq+2
    ldx #$c2                ; enable, loop, signed, 8 bit
    lda H_FLAGS
    and #F_AUDIO16
    beq +
    ldx #$c3                ; 16 bit
+   stx ctrl_val
    ; channel 0: left (or both sides when mono)
    lda #<AUD_L
    sta $d721
    sta $d72a
    lda #>AUD_L
    sta $d722
    sta $d72b
    lda #$01
    sta $d723
    sta $d72c
    lda #<(AUD_L+AUD_BYTES)
    sta $d727
    lda #>(AUD_L+AUD_BYTES)
    sta $d728
    lda #$ff
    sta $d729
    ; channel 2: right
    lda #<AUD_R
    sta $d741
    sta $d74a
    lda #>AUD_R
    sta $d742
    sta $d74b
    lda #$01
    sta $d743
    sta $d74c
    lda #<(AUD_R+AUD_BYTES)
    sta $d747
    lda #>(AUD_R+AUD_BYTES)
    sta $d748
    lda #$ff
    sta $d749
    lda stereo
    bne .st
    lda #$ff                ; mono: channel 0 on both sides
    sta $d71c
    lda #0
    sta $d71e
    bra .fr
.st:
    lda #0
    sta $d71c
    sta $d71e
.fr:
    jsr audio_freq_on
    lda #$80                ; audio DMA on (through the mixer)
    sta $d711
    jsr sync_init
    ; silence in the rings
    ldx #JT_CLR
    lda #3
    sta JOBS+J_CMD,x
    lda #<($e000-AUD_L)
    sta JOBS+J_CNT,x
    lda #>($e000-AUD_L)
    sta JOBS+J_CNT+1,x
    lda #0
    sta JOBS+J_SRC,x
    lda #<AUD_L
    sta JOBS+J_DST,x
    lda #>AUD_L
    sta JOBS+J_DST+1,x
    lda #$01
    sta JOBS+J_DST+2,x
    lda #JT_CLR
    sta $d705
    rts

audio_freq_on:
    lda aud_freq
    sta $d724
    sta $d744
    lda aud_freq+1
    sta $d725
    sta $d745
    lda aud_freq+2
    sta $d726
    sta $d746
    rts

audio_freq_off:
    lda #0
    sta $d724
    sta $d725
    sta $d726
    sta $d744
    sta $d745
    sta $d746
    rts

audio_start:                ; first flip
    lda ctrl_val
    sta $d720
    ldx stereo
    beq +
    sta $d740
+   rts

audio_stop:
    lda #0
    sta $d720
    sta $d740
    rts

; =============================================================================
; streaming
; =============================================================================
!zone stream
stream_reset:
    ldx #0
    lda #0
-   sta written,x
    inx
    cpx #4
    bne -
    sta cstart
    sta cstart+1
    sta cstart+2
    sta cstart+3
    sta sd_pend
    sta awritten
    sta awritten+1
    sta awritten+2
    sta awritten+3
    sta aw_blk
    sta ar_blk
    sta pidle
    sta pchk
    sta wp
    sta wp+1
    sta rp
    sta rp+1
    sta rp+3
    lda #RING_BANK
    sta wp+2
    sta rp+2
    ; extents: start at file sector 1 (sector 0 is the header)
    lda #<EXTENTS
    sta ext_ptr
    lda #>EXTENTS
    sta ext_ptr+1
    jsr ext_load
    jsr ext_advance
    ; sectors to read = need - 1
    sec
    lda need
    sbc #1
    sta file_left
    lda need+1
    sbc #0
    sta file_left+1
    lda need+2
    sbc #0
    sta file_left+2
    lda need+3
    sbc #0
    sta file_left+3
    lda #$80
    sta sd_act
    rts

ext_load:                   ; ext_sec/ext_left from the entry at ext_ptr
    ldy #0
-   lda (ext_ptr),y
    sta BP+ext_sec,y
    iny
    cpy #8                  ; ext_sec and ext_left are adjacent
    bne -
    rts

ext_advance:                ; step the cursor one sector
    inc ext_sec
    bne +
    inc ext_sec+1
    bne +
    inc ext_sec+2
    bne +
    inc ext_sec+3
+   lda ext_left
    bne +
    lda ext_left+1
    bne ++
    lda ext_left+2
    bne +++
    dec ext_left+3
+++ dec ext_left+2
++  dec ext_left+1
+   dec ext_left
    lda ext_left
    ora ext_left+1
    ora ext_left+2
    ora ext_left+3
    bne +
    clc
    lda ext_ptr
    adc #8
    sta ext_ptr
    lda ext_ptr+1
    adc #0
    sta ext_ptr+1
    jsr ext_load
+   rts

; --- the reader, run by SDPOLL while sd_act is set.  Three steps:
;   1. a finished read: the sector goes into the ring if nothing waits in the
;      attic buffer and the ring has room, else into the attic buffer;
;   2. the next read, if the attic buffer could take the sector;
;   3. while the card reads, the pump: attic buffer -> ring, PUMP_PAGES pages
;      at most (attic RAM reads cost about 16 cycles a byte, so a pump step is
;      kept shorter than a sector read).  From the wait loops (pidle) it pumps
;      whenever the ring has room; while a frame is decoded only when the ring
;      is half empty, so the pump mostly uses the time spent waiting for the
;      vblank and heavy frames are not slowed down.
; `written` counts stream bytes in the ring, `awritten` bytes read from the
; card; [written, awritten) waits in the attic buffer at offset mod 7 MB.
; Both are multiples of 512, so an attic address is a 64 KB block index
; (aw_blk, ar_blk) plus bits 8-15 of the offset.
!zone reader
sd_service:
    bit sd_pend
    bmi +
    jmp .issue
+   lda $d680
    and #$03
    beq +
    jmp .busy               ; the read is still running
+
!if THROTTLE {
    ; emulated card: the sector is ready THROTTLE/8 raster lines after the
    ; issue (raster lines, not the CIA: Xemu's CIA misbehaves when polled)
    jsr raster_now          ; A/X = line
    sec
    sbc sd_t0
    sta stmp
    txa
    sbc sd_t0+1
    sta stmp+1
    bpl +
    clc                     ; wrapped: + lines per frame
    lda stmp
    adc nlines
    sta stmp
    lda stmp+1
    adc nlines+1
    sta stmp+1              ; elapsed lines (0..nlines-1)
+
    asl stmp                ; x 8
    rol stmp+1
    asl stmp
    rol stmp+1
    asl stmp
    rol stmp+1
    lda stmp+1
    cmp #>THROTTLE
    bcc .notyet
    bne +
    lda stmp
    cmp #<THROTTLE
    bcs +
.notyet:
    jmp .busy
+
}
    lda $d680
    and #$40
    beq +
    jmp sd_error
+   lda #0
    sta retries
!if BENCH {
    inw b_rec+10            ; sectors read during this frame
}
    jsr attic_pages
    bne .to_attic           ; others wait before it: keep the order
    jsr ring_free
    cmp #2
    bcc .to_attic
    lda wp                  ; the sector -> ring
    sta JOBS+JT_SD+J_DST
    lda wp+1
    sta JOBS+JT_SD+J_DST+1
    lda wp+2
    sta JOBS+JT_SD+J_DST+2
    lda #JT_SD
    sta $d705
    lda #2
    jsr ring_advance
    jmp .stored
.to_attic:
    lda awritten+1          ; the sector -> attic buffer
    sta JOBS+JT_SDA+J_DST+1
    lda aw_blk
    and #$0f
    sta JOBS+JT_SDA+J_DST+2
    lda aw_blk
    lsr
    lsr
    lsr
    lsr
    clc
    adc #ATTIC_MB
    sta JOBS+JT_SDA+J_DSTMB
    lda #JT_SDA
    sta $d705
.stored:
    clc                     ; awritten += 512
    lda awritten+1
    adc #2
    sta awritten+1
    bcc +
    inw awritten+2
    inc aw_blk
    lda aw_blk
    cmp #ATTIC_BLKS
    bne +
    lda #0
    sta aw_blk
+   inc sectors
    bne +
    inc sectors+1
    bne +
    inw sectors+2
+   lda #0
    sta sd_pend

.issue:
    bit sd_pend
    bmi .pump               ; a read is in flight
    lda file_left
    ora file_left+1
    ora file_left+2
    ora file_left+3
    beq .pump
    jsr attic_pages         ; room for one more sector in the attic buffer?
    lda apg+1
    cmp #>(ATTIC_PAGES - 2)
    bcc .read
    bne .pump
    lda apg
    cmp #<(ATTIC_PAGES - 2)
    bcc .read
    bne .pump
.read:
    ldx #3
-   lda ext_sec,x
    sta $d681,x
    dex
    bpl -
    lda #$02
    sta $d680
    jsr raster_now          ; when it was issued (for the pump, and THROTTLE)
    sta sd_t0
    stx sd_t0+1
    lda #$80
    sta sd_pend
    sta pchk                ; the pump may work early in this read
    jsr ext_advance
    lda file_left           ; file_left--
    bne +
    lda file_left+1
    bne ++
    lda file_left+2
    bne +++
    dec file_left+3
+++ dec file_left+2
++  dec file_left+1
+   dec file_left
                                ; (on to the pump while the card reads)

.pump:                      ; while the card reads: attic buffer -> ring
    jsr attic_pages
    bne +
    jmp .nopump
+
    bit pidle               ; from a wait loop: pump whenever the ring has room
    bmi .p_when
    jsr ring_free           ; while decoding: only once the ring is half empty
    cmp #254
    beq .p_when
.p_off:
    lda #0                  ; not during the rest of this read
    sta pchk
    rts
.p_when:
    ; a read in flight is collected late if a pump step is still running when
    ; it finishes: in short steps, and only those that end before the read
    ; does (on an R6 the card takes ~9 of the 312 lines a frame for a sector;
    ; 256 bytes from attic RAM take 1.6)
    ldy #PUMP_PAGES
    bit sd_pend
    bpl .p_size
    jsr since_issue
    cmp #PUMP_WINDOW
    bcs .p_off
    ldy #PUMP_INFL
.p_size:
    ; pages = min(waiting, Y, free in the ring, up to the next 64 KB)
    sty plen
    lda apg+1
    bne +
    lda apg
    cmp plen
    bcs +
    sta plen
+
    jsr ring_free
    cmp plen
    bcs +
    sta plen
+   sec
    lda #0
    sbc written+1           ; pages to the next 64 KB of the offset (0 = 256)
    beq +
    cmp plen
    bcs +
    sta plen
+   lda plen
    beq .nopump
    lda written+1           ; attic (ar_blk, written bits 8-15) -> wp
    sta JOBS+JT_PUMP+J_SRC+1
    lda ar_blk
    and #$0f
    sta JOBS+JT_PUMP+J_SRC+2
    lda ar_blk
    lsr
    lsr
    lsr
    lsr
    clc
    adc #ATTIC_MB
    sta JOBS+JT_PUMP+J_SRCMB
    lda wp
    sta JOBS+JT_PUMP+J_DST
    lda wp+1
    sta JOBS+JT_PUMP+J_DST+1
    lda wp+2
    sta JOBS+JT_PUMP+J_DST+2
    lda #0
    sta JOBS+JT_PUMP+J_CNT
    lda plen
    sta JOBS+JT_PUMP+J_CNT+1
    lda #JT_PUMP
    sta $d705
    lda plen
    jmp ring_advance        ; (stays awake)
.nopump:
    lda #0
    sta pchk
    bit sd_pend
    bmi +
    sta sd_act              ; nothing in flight, to read or to pump: sleep
+   rts                     ; until a chunk is released

.busy:                      ; a read is running.  From a wait loop: on to the
    bit pidle               ; pump.  While decoding only if the pump may be
    bmi +                   ; due in this read (pchk), so that the decoder's
    bit pchk                ; polls stay cheap
    bmi +
    rts
+   jmp .issue

; --- A = raster lines since the read was issued (wraps after a frame).  Keeps Y.
since_issue:
    jsr raster_now
    sec
    sbc sd_t0
    sta stmp
    txa
    sbc sd_t0+1
    sta stmp+1
    bpl +
    clc                     ; wrapped: + lines per frame
    lda stmp
    adc nlines
    sta stmp
    lda stmp+1
    adc nlines+1
    sta stmp+1
+   lda stmp+1
    beq +
    lda #255
    rts
+   lda stmp
    rts

; --- apg = pages waiting in the attic buffer; Z set if none.  Keeps X, Y.
attic_pages:
    sec
    lda awritten+1
    sbc written+1
    sta apg
    lda awritten+2
    sbc written+2
    sta apg+1
    ora apg
    rts

; --- A = free pages in the ring (even, at most 254).  Data from cstart on is
; still needed; written - cstart is at most 128 KB.
ring_free:
    sec
    lda written
    sbc cstart
    sta stmp
    lda written+1
    sbc cstart+1
    sta stmp+1
    lda written+2
    sbc cstart+2
    tax                     ; X:stmp+1 = used pages, rounded up below
    lda stmp
    beq +
    inc stmp+1
    bne +
    inx
+   cpx #1
    bcc .cap                ; under 64 KB used
    bne .none               ; 128 KB used
    lda stmp+1
    beq .cap
    eor #$ff                ; 256 - used pages
    clc
    adc #1
    and #$fe
    rts
.cap:
    lda #254
    rts
.none:
    lda #0
    rts

; --- the ring took A pages at wp: advance wp, written and ar_blk
ring_advance:
    sta stmp
    clc
    adc wp+1
    sta wp+1
    bcc +
    inc wp+2
    lda wp+2
    cmp #RING_BANK+2
    bne +
    lda #RING_BANK
    sta wp+2
+   clc
    lda written+1
    adc stmp
    sta written+1
    bcc +
    inw written+2
    inc ar_blk
    lda ar_blk
    cmp #ATTIC_BLKS
    bne +
    lda #0
    sta ar_blk
+   rts

sd_error:
    lda #$45                ; clear the error and read the sector again
    sta $d680
    lda #$44
    sta $d680
    inc retries
    lda retries
    cmp #20
    bcc +
    lda #7
    jmp fatal
+   lda #$02                ; $D681-$D684 still hold the sector: read it again
    sta $d680
    rts

; --- current VIC-II raster line in A (low) / X (high)
raster_now:
    ldx #0
    lda $d011
    bpl +
    inx
+   lda $d012
    rts

; --- advance rp past a full bank
rp_bank:
    pha
    inc rp+2
    lda rp+2
    cmp #RING_BANK+2
    bne +
    lda #RING_BANK
    sta rp+2
+   pla
    rts

; --- rp += dn (no data used)
rp_skip:
    clc
    lda rp
    adc dn
    sta rp
    lda rp+1
    adc dn+1
    sta rp+1
    bcc +
    jsr rp_bank
+   rts

; --- wait until `tmp` bytes from cstart are in the ring
wait_avail:
-   sec
    lda written
    sbc cstart
    sta rtmp
    lda written+1
    sbc cstart+1
    sta rtmp+1
    lda written+2
    sbc cstart+2
    ora #0
    bne +                   ; >= 64 KB: plenty
    lda written+3
    sbc cstart+3
    bne +
    lda rtmp+1
    cmp tmp+1
    bcc .wait
    bne +
    lda rtmp
    cmp tmp
    bcs +
.wait:
!if BENCH {
    inw b_rec+12            ; data-wait polls during this frame
}
    jsr poll_once
    bit quit
    bpl wait_avail
    jmp stop
+   rts

poll_once:
    lda #$80
    sta pidle
    +SDPOLL
    lda #0
    sta pidle
    lda $d610               ; keys: Space pauses, any other stops playback
    beq +
    sta $d610
    cmp #$20
    beq toggle_pause
    lda #$80
    sta quit
+   rts

toggle_pause:               ; the clock, the picture and the sound wait together
    sei
    lda upause
    eor #$80
    sta upause
    bmi .on
    lda aud_run             ; resume (unless a stall still holds the sound)
    cmp #$80
    bne +
    jsr audio_freq_on       ; (the sound sync refines it at the next vblank)
+   lda sid_on
    beq +
    lda #$0f                ; a SID tune: volume back (a tune that sets its
    sta $d418               ; filters only now and then keeps them off until then)
+   cli
    rts
.on:
    lda aud_run
    cmp #$80
    bne +
    jsr audio_freq_off
+   lda sid_on
    beq +
    lda #0
    sta $d418
+   cli
    rts

; =============================================================================
; main loop
; =============================================================================
!zone play
play:
    lda #0
    sta upause
    jsr stream_reset
    lda #0
    sta frame_ready
    sta playing
    sta pal_pend
    sta aud_run
    sta stalls
    sta stalls+1
    sta shown
    sta shown+1
    sta frame_no
    sta frame_no+1
    sta awp
    sta awp+1
    sta cur
    sta cur+1
    sta quit
    lda #FB_A
    sta bk
    lda #FB_B
    sta fr
    lda H_SIDLOAD
    sta sid_dst
    lda H_SIDLOAD+1
    sta sid_dst+1
    ; preroll: until H_PREROLL bytes are read (or the whole stream), and the
    ; ring is full or holds all that was read
.pre:
    jsr poll_once
    bit sd_act
    bpl .pre_done           ; the reader is idle: as full as it gets
    lda awritten+3
    cmp H_PREROLL+3
    bcc .pre
    bne .pre_fill
    lda awritten+2
    cmp H_PREROLL+2
    bcc .pre
    bne .pre_fill
    lda awritten+1
    cmp H_PREROLL+1
    bcc .pre
    bne .pre_fill
    lda awritten
    cmp H_PREROLL
    bcc .pre
.pre_fill:
    jsr attic_pages
    beq .pre_done
    jsr ring_free
    cmp #2
    bcs .pre
.pre_done:
!if BENCH {
    lda #0
    sta b_ptr
    sta b_ptr+1
    sta b_ptr+2
!ifdef BENCHCHIP {
    lda #$e0                ; records in chip RAM at $1E000 (up to 384 frames)
    sta b_ptr+1
    lda #$01
    sta b_ptr+2
    lda #$00
    sta JOBS+JT_ATTIC+J_DSTMB
}
    lda #$08
    sta b_ptr+3
    sta in_frame            ; (non-zero: the first frame starts at its first chunk)
    lda #0
    sta in_frame
}
    ; raster interrupt at the bottom border
    lda #254                ; a few lines into the vertical blank
    sta $d012
    lda #$80
    trb $d011
    lda #$01
    sta $d01a
    cli
!if BENCH {
    ; CPU speed check: loop iterations in one vblank period (~14 cycles each)
    lda vbl
-   cmp vbl
    beq -
    lda #0
    sta calib
    sta calib+1
    lda vbl
-   inw calib
    cmp vbl
    beq -
}

.chunk:
    bit quit
    bpl +
    jmp stop
+   lda #3
    sta tmp
    lda #0
    sta tmp+1
    jsr wait_avail
    +GETB
    sta ctype
    +GETB
    sta clen
    +GETB
    sta clen+1
    clc
    lda clen
    adc #3
    sta tmp
    lda clen+1
    adc #0
    sta tmp+1
    jsr wait_avail
    lda ctype
!if CODEBOOK {
    cmp #CH_UNITS
    bne +
    jsr wait_flip
!if BENCH { jsr bench_start }
    jsr do_units
    jmp .release
+   cmp #CH_CBOOK
    bne +
    jsr do_cbook
    jmp .release
} else {
    cmp #CH_VIDEO
    bne +
    jsr wait_flip
!if BENCH { jsr bench_start }
    jsr run_ops
    jmp .release
}
+   cmp #CH_AUDIO
    bne +
    jsr do_audio
    jmp .release
+   cmp #CH_FRAME
    bne +
    jsr wait_flip           ; (a frame with no changes has no video chunk)
!if BENCH { jsr bench_start }
    jsr do_frame
    jmp .release
+   cmp #CH_PALETTE
    bne +
    jsr wait_flip
!if BENCH { jsr bench_start }
    jsr do_palette
    jmp .release
+   cmp #CH_SID
    bne +
    jsr do_sid
    jmp .release
+   cmp #CH_END
    bne +
    jmp do_end
+   lda #3
    jmp fatal

.release:
    clc                     ; cstart += 3 + clen
    lda cstart
    adc #3
    sta cstart
    bcc +
    inw cstart+1
    bne +
    inc cstart+3
+   clc
    lda cstart
    adc clen
    sta cstart
    lda cstart+1
    adc clen+1
    sta cstart+1
    bcc +
    inw cstart+2
+   lda #$80                ; room in the ring: wake the reader
    sta sd_act
    jmp .chunk

; --- wait until the last decoded frame is on the screen
wait_flip:
    lda frame_ready
    bne +
    rts
+
-   jsr poll_once
    bit quit                ; (paused, the flip would never come)
    bmi +
    lda frame_ready
    bne -
    rts
+   jmp stop

; =============================================================================
; chunk handlers
; =============================================================================
!zone handlers
do_audio:
    bit aud_adp
    bpl +
    jmp do_adpcm
+   lda clen
    sta achunk
    lda clen+1
    sta achunk+1
    lda stereo
    beq +
    lsr achunk+1
    ror achunk
+   lda #<AUD_L
    sta tmp
    lda #>AUD_L
    sta tmp+1
    jsr .chan
    lda stereo
    beq +
    lda #<AUD_R
    sta tmp
    lda #>AUD_R
    sta tmp+1
    jsr .chan
+   ; awp += achunk (mod AUD_BYTES)
    clc
    lda awp
    adc achunk
    sta awp
    lda awp+1
    adc achunk+1
    sta awp+1
    cmp #>AUD_BYTES
    bcc +
    sec
    sbc #>AUD_BYTES
    sta awp+1
+   rts

.chan:                      ; achunk bytes from rp to ring (tmp) + awp, wrapping
    lda achunk
    sta arem
    lda achunk+1
    sta arem+1
    lda awp
    sta tmp2
    lda awp+1
    sta tmp2+1
.piece:
    ; room to the ring end: AUD_BYTES - pos
    sec
    lda #<AUD_BYTES
    sbc tmp2
    sta dn
    lda #>AUD_BYTES
    sbc tmp2+1
    sta dn+1
    lda arem+1              ; dn = min(dn, arem)
    cmp dn+1
    bcc .usen
    bne .go
    lda arem
    cmp dn
    bcs .go
.usen:
    lda arem
    sta dn
    lda arem+1
    sta dn+1
.go:
    clc
    lda tmp
    adc tmp2
    sta JOBS+JT_COPY+J_DST
    lda tmp+1
    adc tmp2+1
    sta JOBS+JT_COPY+J_DST+1
    lda #$01
    sta JOBS+JT_COPY+J_DST+2
    sec                     ; arem -= dn
    lda arem
    sbc dn
    sta arem
    lda arem+1
    sbc dn+1
    sta arem+1
    clc                     ; pos += dn, wraps to 0
    lda tmp2
    adc dn
    sta tmp2
    lda tmp2+1
    adc dn+1
    sta tmp2+1
    cmp #>AUD_BYTES
    bcc +
    lda #0
    sta tmp2
    sta tmp2+1
+   ldx #JT_COPY
    jsr ring_copy
    lda arem
    ora arem+1
    bne .piece
    rts

!if ADPBENCH {
; time with CIA 2 timer A (counts down).  X = slot: 0 do_adpcm, 8 ad_decode,
; 16 SD polls; slot = start (2), CIA ticks (4), calls (2) at adb + X
adb_start:
    phy
    stx adb_slot
    +TICKS
    ldy adb_slot
    sta adb,y
    txa
    sta adb+1,y
    ply
    rts
adb_stop:
    phy
    stx adb_slot
    +TICKS
    sta adb_t1
    stx adb_t1+1
    ldy adb_slot
    sec
    lda adb,y
    sbc adb_t1
    sta adb_t1
    lda adb+1,y
    sbc adb_t1+1
    sta adb_t1+1
    clc
    lda adb+2,y
    adc adb_t1
    sta adb+2,y
    lda adb+3,y
    adc adb_t1+1
    sta adb+3,y
    lda adb+4,y
    adc #0
    sta adb+4,y
    lda adb+5,y
    adc #0
    sta adb+5,y
    clc
    lda adb+6,y
    adc #1
    sta adb+6,y
    lda adb+7,y
    adc #0
    sta adb+7,y
    ply
    rts
}

do_palette:
    ; MAPEDPAL = the hidden bank (already), copy 768 bytes to $FFD3100
    lda #$00
    sta JOBS+JT_IO+J_DST
    lda #$31
    sta JOBS+JT_IO+J_DST+1
    lda #$0d
    sta JOBS+JT_IO+J_DST+2
    lda clen
    sta dn
    lda clen+1
    sta dn+1
    ldx #JT_IO
    jsr ring_copy
    lda #1
    sta pal_pend
    rts

do_sid:
    lda sid_dst
    sta JOBS+JT_COPY+J_DST
    lda sid_dst+1
    sta JOBS+JT_COPY+J_DST+1
    lda #0
    sta JOBS+JT_COPY+J_DST+2
    lda clen
    sta dn
    lda clen+1
    sta dn+1
    clc
    lda sid_dst
    adc clen
    sta sid_dst
    lda sid_dst+1
    adc clen+1
    sta sid_dst+1
    ldx #JT_COPY
    jsr ring_copy
    ; all of it in?  start the tune
    lda sid_dst
    sec
    sbc H_SIDLOAD
    sta tmp
    lda sid_dst+1
    sbc H_SIDLOAD+1
    cmp HDR+$2a
    bne +
    lda tmp
    cmp HDR+$29
    bne +
    jsr sid_start
+   rts

do_frame:
!if VERIFY {
    jsr checksum
    lda clen
    cmp #8
    bcc .nocs
    ldx #0
-   +GETB
    cmp csum1,x
    bne .bad
    inx
    cpx #8
    bne -
    bra .csok
.bad:
    inx                     ; skip the rest of the stored sum
    cpx #8
    beq +
    +GETB
    bra .bad
+   lda bad
    ora bad+1
    bne +
    lda frame_no
    sta first_bad
    lda frame_no+1
    sta first_bad+1
+   inw bad
    lda #2
    sta $d020
    bra .csok
.nocs:
    lda clen
    sta dn
    lda clen+1
    sta dn+1
    jsr rp_skip
.csok:
} else {
    lda clen
    sta dn
    lda clen+1
    sta dn+1
    jsr rp_skip
}
!if BENCH {
    jsr bench_record
}
    ; hand the frame to the raster interrupt
    lda #$00
    ldx bk
    cpx #FB_A
    beq +
    lda #$08
+   sta flip_scr
    lda #1
    sta frame_ready
    lda #$80
    sta playing
    ; next frame goes to the other buffer
    lda bk
    ldx fr
    sta fr
    stx bk
    lda #0
    sta cur
    sta cur+1
    inw frame_no
    rts

do_end:
    jsr wait_flip           ; last frame on screen
    lda #0                  ; nothing more is due
    sta playing
    ; let it show for a frame, then stop the sound
    lda vbl
    clc
    adc #3
-   cmp vbl
    bne -
    jsr audio_stop
    lda #0
    sta playing
!if NOLOOP {
    lda #$a5
    sta done
-   lda $d610               ; (test builds wait here; a key returns to BASIC)
    beq -
    sta $d610
    jmp stop
} else {
!if UNIVERSAL {
    bit uloop               ; the menu's loop setting
    bmi +
    jmp stop
+
}
    sei
    lda #0
    sta $d01a
    lda #$08                ; show map B while frame 0 is drawn into A
    sta $d061
    jsr clear_buffers
    jsr audio_init
    jmp play
}

stop:
    lda #0
    sta errcode
    jmp exit_basic

; =============================================================================
; ring_copy: dn bytes from rp to the destination already set in template X,
; advancing rp; split at 64 KB banks of the ring.  X = template.
; =============================================================================
!zone ringcopy
ring_copy:
    stx .t+1
.loop:
.t: ldx #0
    ; m = min(dn, $10000 - rp16)
    lda dn
    sta n
    lda dn+1
    sta n+1
    lda rp
    ora rp+1
    beq .whole              ; at a bank start: the whole of dn fits
    sec
    lda #0
    sbc rp
    sta rtmp
    lda #0
    sbc rp+1
    sta rtmp+1              ; rtmp = $10000 - rp16
    lda dn+1
    cmp rtmp+1
    bcc .whole
    bne .cut
    lda dn
    cmp rtmp
    bcc .whole
    beq .whole
.cut:
    lda rtmp
    sta n
    lda rtmp+1
    sta n+1
.whole:
    lda rp
    sta JOBS+J_SRC,x
    lda rp+1
    sta JOBS+J_SRC+1,x
    lda rp+2
    sta JOBS+J_SRC+2,x
    ; dn -= n, rp += n
    sec
    lda dn
    sbc n
    sta dn
    lda dn+1
    sbc n+1
    sta dn+1
    clc
    lda rp
    adc n
    sta rp
    lda rp+1
    adc n+1
    sta rp+1
    bcc +
    jsr rp_bank
+   lda n
    sta cnt
    lda n+1
    sta cnt+1
    jsr dma_n               ; advances the template's destination
    lda dn
    ora dn+1
    bne .loop
    rts

; =============================================================================
; dma_n: run template X for cnt bytes, in pieces of 1 KB with an SD poll
; between them.  Advances the template's source and destination.
; =============================================================================
!zone dman
dma_n:
    stx .x+1
.loop:
    lda cnt+1
    cmp #4
    bcc .last
    bne .piece
    lda cnt
    beq .last
.piece:
    lda #0
    sta JOBS+J_CNT,x
    lda #4
    sta JOBS+J_CNT+1,x
    txa
    sta $d705
    clc
    lda JOBS+J_DST+1,x
    adc #4
    sta JOBS+J_DST+1,x
    bcc +
    inc JOBS+J_DST+2,x
+   clc
    lda JOBS+J_SRC+1,x
    adc #4
    sta JOBS+J_SRC+1,x
    bcc +
    inc JOBS+J_SRC+2,x
+   sec
    lda cnt+1
    sbc #4
    sta cnt+1
    +SDPOLL
.x: ldx #0
    bra .loop
.last:
!if BENCH {
    lda cnt
    ora cnt+1
    bne +
    inc zero_jobs
    stx zero_tmpl
+
}
    lda cnt
    sta JOBS+J_CNT,x
    lda cnt+1
    sta JOBS+J_CNT+1,x
    txa
    sta $d705
    ; leave the template pointing after the job (callers continue from it)
    clc
    lda JOBS+J_DST,x
    adc cnt
    sta JOBS+J_DST,x
    lda JOBS+J_DST+1,x
    adc cnt+1
    sta JOBS+J_DST+1,x
    bcc +
    inc JOBS+J_DST+2,x
+   rts

; =============================================================================
; video ops
; =============================================================================
!if CODEBOOK {
; =============================================================================
; codebook decoder (rust/jgl/src/cbook.rs is the reference).  cur = byte
; offset of the next 8x4 unit in the back buffer (32 bytes each).  Coded units
; are built in CB_OUT and copied by one DMA job per 8 (or per run end).
; =============================================================================
!zone cbook
; CH_CBOOK: book id, then 32 groups: a mask byte and 4 bytes per set bit
do_cbook:
    +GETB
    asl
    asl
    clc
    adc #>CB_D
    sta .t0+2
    adc #1
    sta .t1+2
    adc #1
    sta .t2+2
    adc #1
    sta .t3+2
    ldx #0
.group:
    +GETB
    sta cb_mask
    ldy #8
.bit:
    lsr cb_mask
    bcc .next
    +GETB
.t0: sta CB_D,x
    +GETB
.t1: sta CB_D+$100,x
    +GETB
.t2: sta CB_D+$200,x
    +GETB
.t3: sta CB_D+$300,x
.next:
    inx
    dey
    bne .bit
    txa
    bne .group
    rts

; CH_UNITS: runs TTnnnnnn (n+1 units): 0 skip, 1 copy from the front buffer,
; 2 coded (mode byte, left half's data, right half's), 3 end of chunk
do_units:
    lda #<CB_IN             ; stage the chunk
    sta JOBS+JT_COPY+J_DST
    lda #>CB_IN
    sta JOBS+JT_COPY+J_DST+1
    lda #0
    sta JOBS+JT_COPY+J_DST+2
    lda clen
    sta dn
    lda clen+1
    sta dn+1
    ldx #JT_COPY
    jsr ring_copy
    lda #<CB_IN
    sta inp
    lda #>CB_IN
    sta inp+1
    ldz #0
.run:
    +SDPOLL
    jsr .rebase
    lda (inp),z
    inz
    tax
    and #$3f
    sta cb_n
    txa
    and #$c0
    beq .skip
    cmp #$40
    beq .prev
    cmp #$80
    bne +
    jmp .coded
+   ldz #0                  ; end of chunk (the stream reader needs Z = 0)
    rts

.skip:
    jsr .nbytes
    jsr .advance
    bra .run

.prev:
    jsr .nbytes
    ldx #JT_COPY
    lda cur
    sta JOBS+J_SRC,x
    sta JOBS+J_DST,x
    lda cur+1
    sta JOBS+J_SRC+1,x
    sta JOBS+J_DST+1,x
    lda fr
    sta JOBS+J_SRC+2,x
    lda bk
    sta JOBS+J_DST+2,x
    lda cb_cnt
    sta cnt
    lda cb_cnt+1
    sta cnt+1
    jsr dma_n
    jsr .advance
    bra .run

.nbytes:                    ; cb_cnt = (cb_n + 1) * 32
    lda cb_n
    clc
    adc #1
    sta cb_cnt
    lda #0
    sta cb_cnt+1
    ldx #5
-   asl cb_cnt
    rol cb_cnt+1
    dex
    bne -
    rts

.advance:                   ; cur += cb_cnt
    clc
    lda cur
    adc cb_cnt
    sta cur
    lda cur+1
    adc cb_cnt+1
    sta cur+1
    rts

.rebase:                    ; inp += Z, Z = 0 (Z stays small: a unit is at most 33 bytes)
    tza
    beq +
    clc
    adc inp
    sta inp
    bcc ++
    inc inp+1
++  ldz #0
+   rts

.coded:
    ldx cb_n
    inx
    stx cb_left
    lda cur
    sta cb_dst
    lda cur+1
    sta cb_dst+1
    ldy #0                  ; staging offset
.unit:
    cpz #$c0
    bcc +
    jsr .rebase
+   lda (inp),z
    inz
    sta cb_mode
    and #3
    jsr .half
    tya
    clc
    adc #4
    tay
    lda cb_mode
    lsr
    lsr
    and #3
    jsr .half
    tya
    clc
    adc #28
    tay
    clc                     ; cur += 32
    lda cur
    adc #32
    sta cur
    bcc +
    inc cur+1
+   tya
    bne +
    jsr .flush              ; 8 units staged
+   dec cb_left
    bne .unit
    tya
    beq +
    jsr .flush
+   jmp .run

.flush:                     ; CB_OUT (Y bytes, 0 = 256) -> back buffer at cb_dst
    ldx #JT_COPY
    lda #<CB_OUT
    sta JOBS+J_SRC,x
    lda #>CB_OUT
    sta JOBS+J_SRC+1,x
    lda #0
    sta JOBS+J_SRC+2,x
    lda cb_dst
    sta JOBS+J_DST,x
    lda cb_dst+1
    sta JOBS+J_DST+1,x
    lda bk
    sta JOBS+J_DST+2,x
    tya
    sta JOBS+J_CNT,x
    lda #0
    cpy #0
    bne +
    lda #1
+   sta JOBS+J_CNT+1,x
    txa
    sta $d705
    clc
    lda cb_dst
    adc JOBS+JT_COPY+J_CNT
    sta cb_dst
    lda cb_dst+1
    adc JOBS+JT_COPY+J_CNT+1
    sta cb_dst+1
    +SDPOLL                 ; (the reader may use Y)
    ldy #0
    rts

.half:                      ; A = mode, Y = the half's staging offset
    asl
    tax
    jmp (.htab,x)
.htab:      !word cb_det, cb_smo, cb_raw, cb_bad

cb_bad:
    lda #4
    jmp fatal

; detailed: four patterns from CB_D, one per 2x2 quadrant
!macro CB_QUAD .o {
    lda (inp),z
    inz
    tax
    lda CB_D,x
    sta CB_OUT+.o,y
    lda CB_D+$100,x
    sta CB_OUT+.o+1,y
    lda CB_D+$200,x
    sta CB_OUT+.o+8,y
    lda CB_D+$300,x
    sta CB_OUT+.o+9,y
}
cb_det:
    +CB_QUAD 0
    +CB_QUAD 2
    +CB_QUAD 16
    +CB_QUAD 18
    rts

; smooth: one pattern from CB_S, each pixel doubled
!macro CB_SQ .k, .o {
    lda CB_S+.k*$100,x
    sta CB_OUT+.o,y
    sta CB_OUT+.o+1,y
    sta CB_OUT+.o+8,y
    sta CB_OUT+.o+9,y
}
cb_smo:
    lda (inp),z
    inz
    tax
    +CB_SQ 0, 0
    +CB_SQ 1, 2
    +CB_SQ 2, 16
    +CB_SQ 3, 18
    rts

; raw: 16 indices, row by row
cb_raw:
!for .r, 0, 3 {
!for .c, 0, 3 {
    lda (inp),z
    inz
    sta CB_OUT + .r*8 + .c,y
}
}
    rts

} else {
!zone ops
run_ops:
!if BENCH {
}
.op:
    +SDPOLL
    +GETB
    tax
    and #$1f
    beq .ext
    cmp #30
    bcs .long
    sta n
    lda #0
    sta n+1
    txa
    lsr
    lsr
    lsr
    lsr
    and #$0e
    tax
    jmp (optab,x)
.long:
    bne .l31
    +GETB
    clc
    adc #30
    sta n
    lda #0
    adc #0
    sta n+1
    bra .disp
.l31:
    +GETB
    sta n
    +GETB
    sta n+1
.disp:
    txa
    lsr
    lsr
    lsr
    lsr
    and #$0e
    tax
    jmp (optab,x)
.ext:
    cpx #$e0                ; EXT END
    bne +
    rts
+   lda #4
    jmp fatal

optab:
    !word op_skip, op_lit, op_fill, op_prev, op_move, op_mask, op_self, op_bad

op_bad:
    lda #4
    jmp fatal

; cursor += n, destination = back buffer at the old cursor
!macro DST_CUR {
    lda cur
    sta JOBS+J_DST,x
    clc
    adc n
    sta cur
    lda cur+1
    sta JOBS+J_DST+1,x
    adc n+1
    sta cur+1
    lda bk
    sta JOBS+J_DST+2,x
    lda n
    sta cnt
    lda n+1
    sta cnt+1
}

op_skip:
    clc
    lda cur
    adc n
    sta cur
    lda cur+1
    adc n+1
    sta cur+1
    jmp .op

op_fill:
    +GETB
    ldx #JT_FILL
    sta JOBS+J_SRC,x
    +DST_CUR
    jsr dma_n
    jmp .op

op_prev:
    ldx #JT_COPY
    lda cur
    sta JOBS+J_SRC,x
    lda cur+1
    sta JOBS+J_SRC+1,x
    lda fr
    sta JOBS+J_SRC+2,x
    +DST_CUR
    jsr dma_n
    jmp .op

op_move:
    +GETB
    sta tmp
    +GETB
    sta tmp+1
    ldx #JT_COPY
    clc
    lda cur
    adc tmp
    sta JOBS+J_SRC,x
    lda cur+1
    adc tmp+1
    sta JOBS+J_SRC+1,x
    lda fr
    sta JOBS+J_SRC+2,x
    +DST_CUR
    jsr dma_n
    jmp .op

op_self:
    +GETB
    sta tmp
    +GETB
    sta tmp+1
    ldx #JT_COPY
    sec
    lda cur
    sbc tmp
    sta JOBS+J_SRC,x
    lda cur+1
    sbc tmp+1
    sta JOBS+J_SRC+1,x
    lda bk
    sta JOBS+J_SRC+2,x
    +DST_CUR
    jsr dma_n
    jmp .op

op_lit:
    ldx #JT_COPY
    bra .lit
op_mask:
    +GETB
    ldx #JT_MASK
    sta JOBS+J_TVAL,x
.lit:
    lda cur
    sta JOBS+J_DST,x
    lda cur+1
    sta JOBS+J_DST+1,x
    lda bk
    sta JOBS+J_DST+2,x
    clc
    lda cur
    adc n
    sta cur
    lda cur+1
    adc n+1
    sta cur+1
    lda n
    sta dn
    lda n+1
    sta dn+1
    jsr ring_copy
    jmp .op

}   ; CODEBOOK

; =============================================================================
; raster interrupt: the vblank clock, flips, palette switch, audio pause
; =============================================================================
!zone irq
irq:
    pha
    phx
    phy
    phz
    tba
    pha
    lda #>BP
    tab
    cld
    lda $d019
    and #$01
    beq .cia
    sta $d019
    jsr vblank
.cia:
    lda sid_on
    beq .out
    lda $dc0d
    and #$01
    beq .out
    bit upause
    bmi .out
    jsr sid_play
.out:
    pla
    tab
    plz
    ply
    plx
    pla
nmi:
    rti

vblank:
    inw vbl
    bit playing
    bmi +
    rts
+   bit upause              ; paused: everything waits
    bpl +
    rts
+   ; itmp = clock + vb_cyc
    clc
    ldq clock
    adcq vb_cyc
    stq itmp
    ; due yet?  (itmp - due >= 0)
    sec
    sbcq due
    bpl .due
    ldq itmp                ; not yet: the clock moves on
    stq clock
    jmp sync_tick
.due:
    lda frame_ready
    bne .flip
    ; due but not decoded: stall, the clock and the audio wait
    inw stalls
    bit aud_run
    bvs +
    bpl +
    jsr audio_freq_off
    lda #$c0
    sta aud_run
+   rts
.flip:
    lda flip_scr
    sta $d061
    lda pal_pend
    beq +
    lda pal_bank            ; show the hidden bank, hide the old one
    eor #1
    sta pal_bank
    asl
    asl
    asl
    asl
    sta ipal                ; BTPALSEL
    lda pal_bank
    eor #1
    lsr
    ror
    ror                     ; MAPEDPAL in bits 7-6
    ora ipal
    sta $d070
    lda #0
    sta pal_pend
+   lda shown
    ora shown+1
    bne .later
    ; first flip: time zero, start the sound
    lda #0
    sta clock
    sta clock+1
    sta clock+2
    sta clock+3
    sta due
    sta due+1
    sta due+2
    sta due+3
    sta due_frac
    sta due_frac+1
    bit aud_on
    bpl .adv
    jsr audio_start
    lda #0
    sta sync_exp
    sta sync_exp+1
    sta sync_exp+2
    sta sync_exp+3
    lda #$80
    sta aud_run
    bra .adv
.later:
    ldq itmp
    stq clock
    bit aud_run             ; resume after a stall
    bvc +
    jsr audio_freq_on
    lda #$80
    sta aud_run
+   jsr sync_tick           ; then the sound follows the clock
.adv:
    clc                     ; due += clk_q + clk_r/clk_n
    ldq due
    adcq clk_q
    stq due
    clc
    lda due_frac
    adc clk_r
    sta due_frac
    lda due_frac+1
    adc clk_r+1
    sta due_frac+1
    lda due_frac+1
    cmp clk_n+1
    bcc +
    bne ++
    lda due_frac
    cmp clk_n
    bcc +
++  sec
    lda due_frac
    sbc clk_n
    sta due_frac
    lda due_frac+1
    sbc clk_n+1
    sta due_frac+1
    inc due
    bne +
    inc due+1
    bne +
    inw due+2
+   lda #0
    sta frame_ready
    inw shown
    rts

; =============================================================================
; SID
; =============================================================================
!zone sid
sid_start:
    lda H_SIDINIT
    sta .init+1
    lda H_SIDINIT+1
    sta .init+2
    lda H_SIDPLAY
    sta .play+1
    lda H_SIDPLAY+1
    sta .play+2
    php
    sei
    lda #0
    tab
    lda H_SIDSONG
    ldx #0
    ldy #0
    ldz #0
.init:
    jsr $ffff
    lda #>BP
    tab
    ldz #0
    plp
    ; CIA 1 timer A at 50 or 60 Hz
    ldx #0
    lda H_SIDSPEED
    beq +
    ldx #2
+   bit $d06f
    bpl +
    inx
    inx
    inx
    inx
+   lda sid_rates,x
    sta $dc04
    lda sid_rates+1,x
    sta $dc05
    lda #$11
    sta $dc0e
    lda #$81
    sta $dc0d
    lda #1
    sta sid_on
    rts

sid_play:
    lda #0
    tab
    ldz #0
.play:
    jsr $ffff
    lda #>BP
    tab
    rts

; CIA ticks: PAL 984375 Hz, NTSC 1022727 Hz
sid_rates:
    !word 19688, 16406      ; PAL: 50, 60 Hz
    !word 20455, 17045      ; NTSC: 50, 60 Hz

; =============================================================================
; verify: Fletcher-style sums over the back buffer, like format.checksum()
; =============================================================================
!if VERIFY {
!zone csum
checksum:
    lda #0
    ldx #7
-   sta csum1,x
    dex
    bpl -
    sta ptr
    sta ptr+1
    sta ptr+3
    lda bk
    sta ptr+2
    lda #<16000
    sta cnt
    lda #>16000
    sta cnt+1
.l:
    ldz #0
    ldq [ptr]
    clc
    adcq csum1
    stq csum1
    clc
    adcq csum2
    stq csum2
    clc
    lda ptr
    adc #4
    sta ptr
    bcc +
    inc ptr+1
+   dew cnt
    bne .l
    ldz #0
    rts
}

; =============================================================================
; bench: one 8-byte record per frame in attic RAM at $8000000
; =============================================================================
!if BENCH {
!zone bench
dma_speed:                  ; raster line after a 64000-byte fill and copy -> dmaspd
-   lda $d012               ; started at line 100 (an R6 in NTSC has no lines 0-7)
    cmp #100
    bne -
    lda $d011
    bmi -
    jsr clear_buffers       ; two fills
    jsr raster
    sta dmaspd
    stx dmaspd+1
-   lda $d012
    cmp #100
    bne -
    lda $d011
    bmi -
    ldx #JT_COPY
    lda #0
    sta JOBS+J_SRC,x
    sta JOBS+J_SRC+1,x
    sta JOBS+J_DST,x
    sta JOBS+J_DST+1,x
    lda #FB_A
    sta JOBS+J_SRC+2,x
    lda #FB_B
    sta JOBS+J_DST+2,x
    lda #<64000
    sta JOBS+J_CNT,x
    lda #>64000
    sta JOBS+J_CNT+1,x
    lda #JT_COPY
    sta $d705
    jsr raster
    sta dmaspd+2
    stx dmaspd+3
    ; 1000 fills of 64 bytes with the decoder's FILL template, CIA2-timed
    ldx #JT_FILL
    lda #<PROBE_N
    sta JOBS+J_CNT,x
    lda #>PROBE_N
    sta JOBS+J_CNT+1,x
    sta JOBS+J_DST,x
    sta JOBS+J_DST+1,x
    lda #FB_A
    sta JOBS+J_DST+2,x
    lda #<PROBE_K
    sta cnt
    lda #>PROBE_K
    sta cnt+1
    +TICKS
    sta dmaspd+4
    stx dmaspd+5
-   lda #JT_FILL
    sta $d705
    dew cnt
    bne -
    +TICKS
    sta dmaspd+6
    stx dmaspd+7
    ; the same 1000 jobs through dma_n (as the op handlers use it)
    lda #<PROBE_K
    sta tmp
    lda #>PROBE_K
    sta tmp+1
    +TICKS
    sta dmaspd+8
    stx dmaspd+9
-   ldx #JT_FILL
    lda #<PROBE_N
    sta cnt
    lda #>PROBE_N
    sta cnt+1
    lda #0
    sta JOBS+J_DST,x
    sta JOBS+J_DST+1,x
    jsr dma_n
    dew tmp
    bne -
    +TICKS
    sta dmaspd+10
    stx dmaspd+11
    ; run_ops on 64 FILL ops of 1000 bytes written into the ring at $20000
    lda #0
    sta ptr
    sta ptr+3
    lda #$e0
    sta ptr+1
    lda #$01                ; $1E000
    sta ptr+2
    ldz #0
    ldx #63
-   lda #$5f                ; FILL, 16-bit length
    sta [ptr],z
    inz
    lda #<1000
    sta [ptr],z
    inz
    lda #>1000
    sta [ptr],z
    inz
    txa
    sta [ptr],z
    inz
    dex
    bne -
    lda #$e0                ; EXT END
    sta [ptr],z
    ldz #0
    lda #0
    sta rp
    sta rp+3
    sta cur
    sta cur+1
    sta sd_act
    lda #$e0
    sta rp+1
    lda #$01
    sta rp+2
    lda #FB_A
    sta bk
!ifdef PROBE_LINE {
-   lda $d011               ; start at raster line PROBE_LINE
    bmi -
-   lda $d012
    cmp #PROBE_LINE
    bne -
}
    +TICKS
    sta dmaspd+12
    stx dmaspd+13
!if CODEBOOK = 0 {
    jsr run_ops             ; (codebook builds have no op decoder to time)
}
    +TICKS
    sta dmaspd+14
    stx dmaspd+15
    ; 64000 bytes attic buffer -> frame buffer A, in CIA ticks
    lda #0
    sta JOBS+JT_PUMP+J_SRC
    sta JOBS+JT_PUMP+J_SRC+1
    sta JOBS+JT_PUMP+J_SRC+2
    sta JOBS+JT_PUMP+J_DST
    sta JOBS+JT_PUMP+J_DST+1
    lda #ATTIC_MB
    sta JOBS+JT_PUMP+J_SRCMB
    lda #FB_A
    sta JOBS+JT_PUMP+J_DST+2
    lda #<64000
    sta JOBS+JT_PUMP+J_CNT
    lda #>64000
    sta JOBS+JT_PUMP+J_CNT+1
    ldy #JT_PUMP
    jsr .probe1
    sta aspd
    stx aspd+1
    ; 64000 bytes frame buffer A -> attic buffer, in CIA ticks
    lda #$00
    sta JOBS+JT_PUMP+J_SRCMB
    lda #ATTIC_MB
    sta JOBS+JT_PUMP+J_DSTMB
    lda #0
    sta JOBS+JT_PUMP+J_SRC
    sta JOBS+JT_PUMP+J_SRC+1
    sta JOBS+JT_PUMP+J_DST
    sta JOBS+JT_PUMP+J_DST+1
    sta JOBS+JT_PUMP+J_DST+2
    lda #FB_A
    sta JOBS+JT_PUMP+J_SRC+2
    lda #<64000
    sta JOBS+JT_PUMP+J_CNT
    lda #>64000
    sta JOBS+JT_PUMP+J_CNT+1
    ldy #JT_PUMP
    jsr .probe1
    sta PROBES
    stx PROBES+1
    lda #ATTIC_MB           ; the pump's template again
    sta JOBS+JT_PUMP+J_SRCMB
    lda #$00
    sta JOBS+JT_PUMP+J_DSTMB
    ; CIA ticks for 125 sector copies SD buffer -> attic (JT_SDA), -> ring (JT_SD),
    ; and for 32 pump jobs of 2 KB attic -> ring
    lda #0
    sta JOBS+JT_SDA+J_DST+1
    sta JOBS+JT_SDA+J_DST+2
    sta JOBS+JT_SD+J_DST
    sta JOBS+JT_SD+J_DST+1
    lda #RING_BANK
    sta JOBS+JT_SD+J_DST+2
    ldy #JT_SDA
    jsr .probe125
    sta PROBES+2
    stx PROBES+3
    ldy #JT_SD
    jsr .probe125
    sta PROBES+4
    stx PROBES+5
    lda #0
    sta JOBS+JT_PUMP+J_SRC
    sta JOBS+JT_PUMP+J_SRC+1
    sta JOBS+JT_PUMP+J_SRC+2
    sta JOBS+JT_PUMP+J_DST
    sta JOBS+JT_PUMP+J_DST+1
    sta JOBS+JT_PUMP+J_CNT
    lda #8
    sta JOBS+JT_PUMP+J_CNT+1
    lda #RING_BANK
    sta JOBS+JT_PUMP+J_DST+2
    lda #ATTIC_MB
    sta JOBS+JT_PUMP+J_SRCMB
    +TICKS
    sta tmp
    stx tmp+1
    ldy #32
-   lda #JT_PUMP
    sta $d705
    dey
    bne -
    +TICKS
    sec
    eor #$ff                ; tmp - now (the timer counts down)
    sec
    adc tmp
    sta PROBES+6
    txa
    eor #$ff
    adc tmp+1
    sta PROBES+7
    jmp clear_buffers       ; the stream assumes both buffers start at zero

.probe1:                    ; A/X = CIA ticks for one job of template Y
    sty .pj+1
    ldy #1
    bra +
.probe125:                  ; A/X = CIA ticks for 125 jobs of template Y
    sty .pj+1
    ldy #125
+   phy
    +TICKS
    sta tmp
    stx tmp+1
    ply
.pj:
-   lda #0
    sta $d705
    dey
    bne -
    +TICKS
    eor #$ff
    sec
    adc tmp
    pha
    txa
    eor #$ff
    adc tmp+1
    tax
    pla
    rts

bench_start:                ; first chunk of a frame after its buffer is free
    lda in_frame
    bne +
    inc in_frame
    +TICKS                  ; CIA 2 timer A: two reads a frame are exact in Xemu
    sta b_rec               ; (polling it in a loop is not, nor is the raster
    stx b_rec+1             ; counter during the vertical blank)
+   rts

raster:                     ; A/X = VIC-II raster line (PAL 0-311; NTSC on an R6 about 8-262)
    ldx #0
    lda $d011
    bpl +
    inx
+   lda $d012
    rts

bench_record:
    +TICKS
    sta b_rec+2
    stx b_rec+3
    lda vbl
    sta b_rec+4
    lda vbl+1
    sta b_rec+5
    lda shown
    sta b_rec+6
    lda shown+1
    sta b_rec+7
    lda stalls
    sta b_rec+8
    lda stalls+1
    sta b_rec+9
    jsr attic_pages
    lda apg
    sta b_rec+14
    lda apg+1
    sta b_rec+15
    ldx #JT_ATTIC
    lda b_ptr
    sta JOBS+J_DST,x
    lda b_ptr+1
    sta JOBS+J_DST+1,x
    lda b_ptr+2
    sta JOBS+J_DST+2,x
!ifndef NOATTIC {
    lda b_ptr+2             ; (they stop below the saved machine state)
    cmp #SV_BANK
    bcs +
    lda #JT_ATTIC
    sta $d705
+
}
    clc
    lda b_ptr
    adc #16
    sta b_ptr
    bcc +
    inw b_ptr+1
+   lda #0
    sta in_frame
    ldx #15
-   sta b_rec,x
    dex
    bpl -
    rts
}

; =============================================================================
; errors after the takeover: back to BASIC with the message
; =============================================================================
!zone fatal
fatal:
    sta errcode
    jmp exit_basic

text_init:                  ; VIC-II style 40x25 text at $0400, white on black
    lda #0
    sta $d01a
    sta $d418
    sta $d711
    lda #$80                ; hot registers back on
    tsb $d05d
    lda $d054               ; (keeping CRT emulation and smoothing)
    and #$28
    sta $d054
    lda #0
    sta $d031
    lda #$1b
    sta $d011
    lda #$c8
    sta $d016
    lda #$14                ; screen $0400, characters from the character ROM
    sta $d018
    lda $dd00
    ora #$03
    sta $dd00
    lda #%11110011          ; edit and show palette bank 3
    sta $d070
    lda #0
    sta $d100
    sta $d200
    sta $d300
    lda #$ff
    sta $d101
    sta $d201
    sta $d301
    lda #0
    sta $d020
    sta $d021
    ldx #0
-   lda #$20
    sta $0400,x
    sta $0500,x
    sta $0600,x
    sta $0700,x
    lda #1
    sta $d800,x
    sta $d900,x
    sta $da00,x
    sta $db00,x
    inx
    bne -
    rts

; print the screen-code string at X:A on row Y; leaves (ptr),y after it
print:
    sta tmp
    stx tmp+1
    lda #0                  ; ptr = $0400 + 40*Y
    sta ptr+1
    tya
    asl
    asl
    asl                     ; *8
    sta ptr
    asl
    rol ptr+1
    asl
    rol ptr+1               ; *32
    clc
    adc ptr
    sta ptr
    lda ptr+1
    adc #$04
    sta ptr+1
    ldy #0
-   lda (tmp),y
    beq +
    sta (ptr),y
    iny
    bne -
+   rts

; print the 32-bit number in tmp at (ptr),y onwards (decimal)
print_dec:
    sty cnt
    ldx #9
-   lda #0
    sta digits,x
--  sec                     ; tmp - 10^x
    lda tmp
    sbc p10_0,x
    sta tmp2
    lda tmp+1
    sbc p10_1,x
    sta tmp2+1
    lda tmp+2
    sbc p10_2,x
    sta tmp2+2
    lda tmp+3
    sbc p10_3,x
    bcc +
    sta tmp+3
    lda tmp2+2
    sta tmp+2
    lda tmp2+1
    sta tmp+1
    lda tmp2
    sta tmp
    inc digits,x
    bra --
+   dex
    bpl -
    ldy cnt
    ldx #9
-   lda digits,x            ; skip leading zeros
    bne +
    dex
    bne -
+
-   lda digits,x
    ora #$30
    sta (ptr),y
    iny
    dex
    bpl -
    rts
p10_0: !byte <1, <10, <100, <1000, <10000, <100000, <1000000, <10000000, <100000000, <1000000000
p10_1: !byte >1, >10, >100, >1000, >10000, >100000, >1000000, >10000000, >100000000, >1000000000
p10_2: !byte ^1, ^10, ^100, ^1000, ^10000, ^100000, ^1000000, ^10000000, ^100000000, ^1000000000
p10_3: !byte 0, 0, 0, 0, 0, 0, 0, 0, 1000000000 >> 24 - 0, 1000000000 >> 24
!if SDBENCH {
; =============================================================================
; SD benchmark: stream the whole file through the player's SD path as fast as
; it goes, consuming each sector at once.  KB/s on screen and in sdb_*.
; =============================================================================
sd_bench:
    jsr stream_reset
    lda #0
    sta playing
    lda #254                ; a few lines into the vertical blank
    sta $d012
    lda #$80
    trb $d011
    lda #$01
    sta $d01a
    cli
    lda vbl                 ; start on a vblank
-   cmp vbl
    beq -
    lda vbl
    sta sdb_v0
    lda vbl+1
    sta sdb_v0+1
.loop:
    +SDPOLL
    ldx #3                  ; everything read is consumed at once
-   lda written,x
    sta cstart,x
    dex
    bpl -
    lda file_left
    ora file_left+1
    ora file_left+2
    ora file_left+3
    beq +
    lda #$80
    sta sd_act
    bra .loop
+   bit sd_pend             ; wait for the last sector
    bmi .loop
    sec
    lda vbl
    sbc sdb_v0
    sta sdb_vbl
    lda vbl+1
    sbc sdb_v0+1
    sta sdb_vbl+1
    sei
    ; KB/s = sectors/2 * 50 / vblanks  (PAL; NTSC 59.94)
    lda sectors
    sta $d770
    lda sectors+1
    sta $d771
    lda sectors+2
    sta $d772
    lda #0
    sta $d773
    lda #25                 ; (sectors * 25) / vblanks = KB/s at 50 Hz
    bit $d06f
    bpl +
    lda #30
+   sta $d774
    lda #0
    sta $d775
    sta $d776
    sta $d777
    ldx #3
-   lda $d778,x             ; product -> dividend
    sta $d770,x
    dex
    bpl -
    lda sdb_vbl
    sta $d774
    lda sdb_vbl+1
    sta $d775
    lda #0
    sta $d776
    sta $d777
-   bit $d70f               ; divider busy
    bmi -
    lda $d76c
    sta sdb_kbs
    lda $d76d
    sta sdb_kbs+1
    jsr text_init
    lda #<msg_sdb
    ldx #>msg_sdb
    ldy #10
    jsr print
    lda sdb_kbs
    sta tmp
    lda sdb_kbs+1
    sta tmp+1
    lda #0
    sta tmp+2
    sta tmp+3
    jsr print_dec
    lda #<msg_sdb2
    ldx #>msg_sdb2
    ldy #12
    jsr print
    ldx #3
-   lda sectors,x
    sta tmp,x
    dex
    bpl -
    jsr print_dec
    lda #<msg_sdb3
    ldx #>msg_sdb3
    ldy #13
    jsr print
    lda sdb_vbl
    sta tmp
    lda sdb_vbl+1
    sta tmp+1
    lda #0
    sta tmp+2
    sta tmp+3
    jsr print_dec
    lda #$a5
    sta done
-   jmp -
msg_sdb:    !scr "sd read speed (kb/s): ", 0
msg_sdb2:   !scr "sectors read: ", 0
msg_sdb3:   !scr "video frames taken: ", 0
}

; =============================================================================
; sound follows the picture.  The player counts time in vblanks of vb_cyc CPU
; cycles, but a display's real period can differ (an R6 in PAL mode runs 0.16%
; fast: 624 lines, not 625), and the sound DMA can lose time under load.  Over
; minutes the sound ring would over- or underflow.  So at every vblank where the
; clock moves, the position the sound should have reached advances by the bytes
; of one vblank; the DMA's real position is compared with it, and the sound rate
; is set to nominal - error / 8 (bytes), at most 0.8% off: a time constant of
; about 2 s, a steady error of a few milliseconds.
; =============================================================================
!zone sync
sync_init:                  ; after audio_init has set aud_freq and the DMA up
    ; sync_bpv = vb_cyc * aud_freq * bytes per sample / 256, by the math unit
    ldx #3
-   lda vb_cyc,x
    sta $d770,x             ; MULTINA
    dex
    bpl -
    lda aud_freq
    sta $d774               ; MULTINB
    lda aud_freq+1
    sta $d775
    lda aud_freq+2
    sta $d776
    lda #0
    sta $d777
    lda ctrl_val
    and #$01                ; 16 bit ($c3): two bytes a sample
    beq +
    asl $d774
    rol $d775
    rol $d776
    rol $d777
+   ldx #3
-   lda $d779,x             ; MULTOUT >> 8
    sta sync_bpv,x
    dex
    bpl -
    ; limit: aud_freq / 128
    lda aud_freq+1
    sta sync_lim
    lda aud_freq+2
    sta sync_lim+1
    lda aud_freq
    asl
    rol sync_lim
    rol sync_lim+1
    lda #$80
    sta sync_on
    rts

sync_tick:                  ; in the vblank interrupt, where the clock moves
    bit sync_on
    bmi +
    rts
+   clc                     ; the expected position, 16.16 bytes in the ring
    lda sync_exp
    adc sync_bpv
    sta sync_exp
    lda sync_exp+1
    adc sync_bpv+1
    sta sync_exp+1
    lda sync_exp+2
    adc sync_bpv+2
    sta sync_exp+2
    lda sync_exp+3
    adc sync_bpv+3
    cmp #>AUD_BYTES         ; wraps at the ring end
    bcc +
    sbc #>AUD_BYTES
+   sta sync_exp+3
    bit aud_run             ; only while the sound plays (not before, not paused)
    bvs +
    bmi .run
+   rts
.run:
-   lda $d72a               ; channel 0's position (read until stable)
    ldx $d72b
    cmp $d72a
    bne -
    sec                     ; e = position - expected, in -$3000..$2fff
    sbc #<AUD_L
    sta itmp
    txa
    sbc #>AUD_L
    sta itmp+1
    sec
    lda itmp
    sbc sync_exp+2
    sta itmp
    lda itmp+1
    sbc sync_exp+3
    bmi .neg
    cmp #$30
    bcc .e
    sbc #$60
    bra .e
.neg:
    cmp #$d0
    bcs .e
    clc
    adc #$60
.e:
    sta itmp+1
    ldx #3                  ; d = e / 8
-   lda itmp+1
    cmp #$80
    ror itmp+1
    ror itmp
    dex
    bne -
    ; clamp to +-sync_lim
    lda itmp+1
    bmi .dneg
    lda itmp
    cmp sync_lim
    lda itmp+1
    sbc sync_lim+1
    bcc .apply
    lda sync_lim
    sta itmp
    lda sync_lim+1
    sta itmp+1
    bra .apply
.dneg:
    clc                     ; d + lim < 0: too far
    lda itmp
    adc sync_lim
    lda itmp+1
    adc sync_lim+1
    bpl .apply
    sec
    lda #0
    sbc sync_lim
    sta itmp
    lda #0
    sbc sync_lim+1
    sta itmp+1
.apply:
    ; rate = aud_freq - d (d > 0: the sound is ahead, so slower)
    lda itmp+1              ; sign-extend d into itmp+2
    and #$80
    beq +
    lda #$ff
+   sta itmp+2
    sec
    lda aud_freq
    sbc itmp
    sta $d724
    sta $d744
    lda aud_freq+1
    sbc itmp+1
    sta $d725
    sta $d745
    lda aud_freq+2
    sbc itmp+2
    sta $d726
    sta $d746
.out:
    rts

aud_adp:    !byte 0         ; bit 7: the sound is ADPCM
sync_on:    !byte 0         ; bit 7: the file has sound
sync_bpv:   !32 0           ; sound bytes per vblank, 16.16
sync_exp:   !32 0           ; where the sound should be, 16.16 bytes into the ring
sync_lim:   !word 0         ; largest change of the rate register

; =============================================================================
; back to BASIC.  At the start the player notes what BASIC's machine looks
; like (save_state: stack, CPU port, VIC, DMA and audio settings, the KERNAL's
; interrupt sources) and copies what playback will overwrite to attic RAM
; (save_memory: the ROM in banks 2-3, bank 1, colour RAM, bank 0 outside the
; player, palette banks 0-1).  exit_basic puts it all back, write-protects the
; ROM again and returns through BASIC's SYS, which restores its memory map.
; =============================================================================
!zone back
sv_vic      = SV            ; $D000-$D07F as BASIC had them
sv_sp       = SV+$80
sv_sph      = SV+$81
sv_01       = SV+$82
sv_d703     = SV+$83
sv_d710     = SV+$84
sv_d711     = SV+$85
sv_d71c     = SV+$86        ; 4
sv_dc0e     = SV+$8a
sv_dd0e     = SV+$8b
sv_cia1m    = SV+$8c        ; interrupt sources the KERNAL had on
sv_cia2m    = SV+$8d
sv_rline    = SV+$8e        ; 2: the KERNAL's raster interrupt line (lo, bit 8 in bit 7)
sv_map_ok   = SV+$90        ; bit 7: $011C holds the SYS memory map (known KERNAL)
upause      = SV+$91        ; bit 7: paused (Space)
sv_d701     = SV+$92        ; BASIC's DMA list address
sv_d702     = SV+$93
sv_d704     = SV+$94


save_state:                 ; at entry: BASIC, the KERNAL and its interrupts are intact
    lda $01
    sta sv_01
    ldx #$7f
-   lda $d000,x
    sta sv_vic,x
    dex
    bpl -
    lda $d703
    sta sv_d703
    lda $d701
    sta sv_d701
    lda $d702
    sta sv_d702
    lda $d704
    sta sv_d704
    lda $d710
    sta sv_d710
    lda $d711
    sta sv_d711
    ldx #3
-   lda $d71c,x
    sta sv_d71c,x
    dex
    bpl -
    lda $dc0e
    sta sv_dc0e
    lda $dd0e
    sta sv_dd0e
    ; the KERNAL's SYS trampoline (in RAM at $0380-$03D2) records the memory
    ; map it sets for the call at $011C; recognise it before relying on that
    lda #0
    sta sv_map_ok
    ldx #11
-   lda $0386,x
    cmp .tramp,x
    bne .unknown
    dex
    bpl -
    ldx sv_sp               ; and the call returns into it
!if UNIVERSAL {
    inx                     ; (through the menu: one return address further up)
    inx
}
    lda $0101,x
    cmp #$9c
    bne .unknown
    lda $0102,x
    cmp #$03
    bne .unknown
    lda #$80
    sta sv_map_ok
.unknown:
    ; the raster line of the KERNAL's interrupt: where the flag comes up; a
    ; second frame lets running CIA timers show which interrupts are enabled
    lda #254                ; (if none shows: line 254, there in PAL and NTSC)
    sta sv_rline
    lda #0
    sta sv_rline+1
    sta sv_cia1m
    sta sv_cia2m
    lda $dc0d
    lda $dd0d
    lda #$ff
    sta $d019
    jsr wait_rflag
    bcs +
    lda $d012
    sta sv_rline
    lda $d011
    and #$80
    sta sv_rline+1
    lda #$ff
    sta $d019
    jsr wait_rflag
+   lda $dc0d               ; IR (bit 7): an enabled source fired
    bpl +
    and #$1f
    sta sv_cia1m
+   lda $dd0d
    bpl +
    and #$1f
    sta sv_cia2m
+   rts
.tramp:     !byte $42, $42, $8d, $1c, $01, $60   ; $0386: stq $011c / rts
            !byte $42, $42, $ad, $1c, $01, $5c   ; $038c: ldq $011c / map

wait_rflag:                 ; C clear when the raster flag came up within ~3 frames
    lda #0
    sta .n
    sta .n+1
    lda #$03
    sta .n+2
-   lda $d019
    lsr
    bcs +
    dec .n
    bne -
    dec .n+1
    bne -
    dec .n+2
    bne -
    sec
    rts
+   clc
    rts
.n:         !byte 0, 0, 0

save_memory:                ; (takeover: MAP off, I/O on, DMA lists set up)
    ldx #0
-   clc
    jsr xfer
    txa
    clc
    adc #10
    tax
    cpx #XFER_N * 10
    bne -
    ldx #0                  ; palette banks 0 and 1 (BASIC may show either)
-   lda $d070
    and #$3f
    sta $d070               ; edit bank 0
    lda $d100,x
    sta SVPAL,x
    lda $d200,x
    sta SVPAL+$100,x
    lda $d300,x
    sta SVPAL+$200,x
    lda #$40
    tsb $d070               ; edit bank 1
    lda $d100,x
    sta SVPAL+$300,x
    lda $d200,x
    sta SVPAL+$400,x
    lda $d300,x
    sta SVPAL+$500,x
    inx
    bne -
    lda sv_vic+$70
    sta $d070
    rts

; xfer: one block between the machine and attic RAM.  X = xfer_tab entry
; (offset), C clear: machine -> attic, C set: back.  X is kept.
xfer:
    jsr xfer_prep
    lda #JT_XFER
    sta $d705
    rts
xfer_prep:
    bcs .back
    lda xfer_tab,x
    sta JOBS+JT_XFER+J_SRC
    lda xfer_tab+1,x
    sta JOBS+JT_XFER+J_SRC+1
    lda xfer_tab+2,x
    sta JOBS+JT_XFER+J_SRC+2
    lda xfer_tab+3,x
    sta JOBS+JT_XFER+J_SRCMB
    lda xfer_tab+4,x
    sta JOBS+JT_XFER+J_DST
    lda xfer_tab+5,x
    sta JOBS+JT_XFER+J_DST+1
    lda xfer_tab+6,x
    sta JOBS+JT_XFER+J_DST+2
    lda #$80
    sta JOBS+JT_XFER+J_DSTMB
    bra .cnt
.back:
    lda xfer_tab+4,x
    sta JOBS+JT_XFER+J_SRC
    lda xfer_tab+5,x
    sta JOBS+JT_XFER+J_SRC+1
    lda xfer_tab+6,x
    sta JOBS+JT_XFER+J_SRC+2
    lda #$80
    sta JOBS+JT_XFER+J_SRCMB
    lda xfer_tab,x
    sta JOBS+JT_XFER+J_DST
    lda xfer_tab+1,x
    sta JOBS+JT_XFER+J_DST+1
    lda xfer_tab+2,x
    sta JOBS+JT_XFER+J_DST+2
    lda xfer_tab+3,x
    sta JOBS+JT_XFER+J_DSTMB
.cnt:
    lda xfer_tab+8,x
    sta JOBS+JT_XFER+J_CNT
    lda xfer_tab+9,x
    sta JOBS+JT_XFER+J_CNT+1
    rts

; machine address (lo, hi, bank, MB), attic address in MB $80 (lo, hi, bank),
; a spare byte, count (0 = 64 KB)
xfer_tab:
    !byte $00, $00, $02, $00,  $00, $00, SV_BANK+0, 0,  $00, $00   ; ROM, bank 2
    !byte $00, $00, $03, $00,  $00, $00, SV_BANK+1, 0,  $00, $00   ; ROM, bank 3
    !byte $00, $00, $01, $00,  $00, $00, SV_BANK+2, 0,  $00, $e0   ; bank 1 $0000-$DFFF
    !byte $00, $00, $08, $ff,  $00, $00, SV_BANK+3, 0,  $00, $08   ; colour RAM, 2 KB
    !byte $00, $60, $00, $00,  $00, $28, SV_BANK+3, 0,  $00, $a0   ; bank 0 $6000-$FFFF
XB0LO = * - xfer_tab
    !byte $00, $00, $00, $00,  $00, $08, SV_BANK+3, 0,  $00, $20   ; bank 0 $0000-$1FFF
XFER_N = (* - xfer_tab) / 10

exit_basic:                 ; from anywhere in playback: the stack is BASIC's again at the end
    sei
    lda #>BP
    tab
    ldz #0
    jsr audio_stop          ; sound off
    jsr audio_freq_off
    lda #0
    sta $d418
    sta $d438
    sta $d01a               ; our interrupts off
    lda #$ff
    sta $d019
    lda #$7f
    sta $dc0d
    sta $dd0d
    lda $dc0d
    lda $dd0d
    lda sv_dc0e             ; CIA timers as they were (stopped / running)
    and #$ef
    sta $dc0e
    lda sv_dd0e
    and #$ef
    sta $dd0e
    ldx #0                  ; let a sector read finish
    ldy #0
-   lda $d680
    and #$03
    beq +
    dex
    bne -
    dey
    bne -
+   lda #$80
    trb $d689
    lda bufsel
    tsb $d689
    ldx #0                  ; memory back, all but bank 0's low 8 KB (it holds the stack)
-   sec
    jsr xfer
    txa
    clc
    adc #10
    tax
    cpx #XB0LO
    bne -
    ldx #0                  ; palette banks 0 and 1
-   lda $d070
    and #$3f
    sta $d070
    lda SVPAL,x
    sta $d100,x
    lda SVPAL+$100,x
    sta $d200,x
    lda SVPAL+$200,x
    sta $d300,x
    lda #$40
    tsb $d070
    lda SVPAL+$300,x
    sta $d100,x
    lda SVPAL+$400,x
    sta $d200,x
    lda SVPAL+$500,x
    sta $d300,x
    inx
    bne -
    lda #$00                ; ROM write protection back on (Hyppo memory trap)
    sta $d641
    clv
    lda sv_d711             ; audio DMA and mixer settings
    sta $d711
    ldx #3
-   lda sv_d71c,x
    sta $d71c,x
    dex
    bpl -
    lda sv_d710
    sta $d710
    lda #1                  ; the DMA list format BASIC used
    trb $d703
    lda sv_d703
    and #1
    tsb $d703
    jsr vic_restore
-   lda $d610               ; keys typed during playback are not for BASIC
    beq +
    sta $d610
    bra -
+   ; bank 0's low 8 KB (zero page, stack, KERNAL and BASIC variables, or a SID
    ; tune's code): no stack use from here until the stack pointer is BASIC's
    lda #0                  ; (the Hyppo trap may have moved the DMA list)
    sta $d702
    sta $d704
    lda #>JOBS
    sta $d701
    ldx #XB0LO
    sec
    jsr xfer_prep
    lda #JT_XFER
    sta $d705
    lda sv_d701             ; BASIC's DMA list address back
    sta $d701
    lda sv_d702
    sta $d702
    lda sv_d704
    sta $d704
    ldx sv_sp
    txs
    ldy sv_sph
    tys
    lda #0
    tab
    ldz #0
    lda sv_01
    sta $01
    bit sv_map_ok           ; BASIC's SYS memory map (KERNAL visible), when known
    bpl +
    ldq $011c
    map
    eom
    ldz #0
+   lda sv_vic+$30
    sta $d030
    ; the KERNAL's interrupts as they were
    lda sv_rline
    sta $d012
    lda $d011
    and #$7f
    ora sv_rline+1
    sta $d011
    lda sv_cia1m
    beq +
    ora #$80
    sta $dc0d
+   lda sv_cia2m
    beq +
    ora #$80
    sta $dd0d
+   lda $dc0d
    lda $dd0d
    lda #$ff                ; return just after the raster interrupt's line, so
    sta $d019               ; nothing interrupts before BASIC's map is back
    jsr wait_rflag
    lda #$ff
    sta $d019
    lda sv_vic+$1a
    sta $d01a
    lda BP+errcode
    beq +
    bit sv_map_ok
    bpl +
    jmp print_error         ; prints through the KERNAL, then cli / rts
+   cli
    rts

vic_restore:
    lda #$80                ; hot registers: VIC-II/III writes re-derive the layout
    tsb $d05d
    lda sv_vic+$31
    sta $d031
    lda sv_vic+$16
    sta $d016
    lda sv_vic+$18
    sta $d018
    lda sv_vic+$11
    and #$7f
    ora sv_rline+1
    sta $d011
    lda #$80                ; then the VIC-IV registers exactly as they were
    trb $d05d
    ldx #0
-   ldy .regs,x
    bmi +
    lda sv_vic,y
    sta $d000,y
    inx
    bra -
+   lda sv_vic+$5d
    sta $d05d
    rts
.regs:      !byte $15, $20, $21, $48, $49, $4a, $4b, $4c, $4d, $4e, $4f, $54
            !byte $58, $59, $5a, $5b, $5c, $5e, $60, $61, $62, $63, $64, $65
            !byte $68, $69, $6a, $6f, $70, $ff

; =============================================================================
; data
; =============================================================================
magic:      !text "JUGL"
vb_pal:     !32 810000      ; CPU cycles per PAL frame (864 x 625 pixels at 27 MHz)
vb_ntsc:    !32 675675      ; NTSC: 858 x 525

errmsg_head: !pet 13, "juggle65: ", 0
errmsgs:    !word em0, em1, em2, em3, em4, em5, em6, em7, em8
em0:        !pet "error", 0
em1:        !pet "bad file name", 0
em2:        !pet "video file not found in this directory", 0
em3:        !pet "cannot read the video file", 0
em4:        !pet "not a juggle65 file, or too new for this player", 0
em5:        !pet "cannot locate the file on the sd card", 0
em6:        !pet "file too fragmented (copy it again)", 0
em7:        !pet "sd card read error", 0
em8:        !pet "file shorter than its header says", 0


            !align 255, 0
fname:      !text "VIDEO.JGL", 0
            !fill 64 - (* - fname), 0
!if UNIVERSAL {
uloop:      !byte $80       ; bit 7: start again at the end (set by the menu)
}

end_of_code:
!if end_of_code > SV { !error "player code runs into the saved state at SV" }
!if end_of_code > EXTENTS { !error "player code overlaps the extent table" }

; =============================================================================
; ADPCM sound (format version 2, F_ADPCM): blocks of 8 samples in 5 bytes.
; Byte 0: shift (bits 7-4), predictor (bits 2-0); bytes 1-4: eight 4-bit codes,
; high nybble first.  sample = predict(s1, s2) + (code - 8) << shift, all in
; 16 bits with wrap-around (rust/jgl/src/adpcm.rs is the reference).  Each
; chunk holds whole blocks of the left (or only) channel, then as many of the
; right.  Decoded in pieces of up to 16 blocks: the DMA stages a piece in
; ADP_IN, the CPU decodes it into ADP_OUT, the DMA copies that into the
; 16-bit audio ring.
; =============================================================================
* = ADP_CODE
!zone adpcm
do_adpcm:
!if ADPBENCH {
    ldx #0
    jsr adb_start
}
    lda #<ADP_IN
    sta inp
    lda #>ADP_IN
    sta inp+1
    lda clen                ; compressed bytes per channel
    sta ad_in
    lda clen+1
    sta ad_in+1
    lda stereo
    beq +
    lsr ad_in+1
    ror ad_in
+   lda #>AUD_L
    sta ad_base
    ldx #0
    jsr ad_chan
    lda ad_pos              ; where the left channel ends is the new awp
    sta ad_end
    lda ad_pos+1
    sta ad_end+1
    lda stereo
    beq +
    lda #>AUD_R
    sta ad_base
    ldx #4
    jsr ad_chan
+   lda ad_end
    sta awp
    lda ad_end+1
    sta awp+1
!if ADPBENCH {
    ldx #0
    jmp adb_stop
} else {
    rts
}

ad_chan:                    ; X = state offset (0 left, 4 right), ad_base = ring
    stx ad_ch
    lda ad_in
    sta ad_left
    lda ad_in+1
    sta ad_left+1
    lda awp
    sta ad_pos
    lda awp+1
    sta ad_pos+1
    lda ADP_ST,x
    sta ad_p
    lda ADP_ST+1,x
    sta ad_p+1
    lda ADP_ST+2,x
    sta ad_q
    lda ADP_ST+3,x
    sta ad_q+1
.piece:
    lda ad_left             ; ad_len = min(ad_left, 80)
    ora ad_left+1
    beq .done
    lda ad_left+1
    bne .full
    lda ad_left
    cmp #80
    bcc +
.full:
    lda #80
+   sta ad_len
    sec
    lda ad_left
    sbc ad_len
    sta ad_left
    lda ad_left+1
    sbc #0
    sta ad_left+1
    lda #<ADP_IN            ; stage the piece
    sta JOBS+JT_COPY+J_DST
    lda #>ADP_IN
    sta JOBS+JT_COPY+J_DST+1
    lda #0
    sta JOBS+JT_COPY+J_DST+2
    sta dn+1
    lda ad_len
    sta dn
    ldx #JT_COPY
    jsr ring_copy
!if ADPBENCH {
    ldx #8
    jsr adb_start
    jsr ad_decode
    ldx #8
    jsr adb_stop
} else {
    jsr ad_decode
}
    jsr ad_out
!if ADPBENCH {
    ldx #16
    jsr adb_start
    +SDPOLL
    ldx #16
    jsr adb_stop
} else {
    +SDPOLL
}
    bra .piece
.done:
    ldx ad_ch
    lda ad_p
    sta ADP_ST,x
    lda ad_p+1
    sta ADP_ST+1,x
    lda ad_q
    sta ADP_ST+2,x
    lda ad_q+1
    sta ADP_ST+3,x
    rts

; --- ADP_OUT (Y bytes, 0 = 256) -> ring at ad_pos, wrapping; advances ad_pos
ad_out:
    lda #<ADP_OUT
    sta JOBS+JT_ADP+J_SRC
    sty JOBS+JT_ADP+J_CNT
    lda #0
    cpy #0
    bne +
    lda #1
+   sta JOBS+JT_ADP+J_CNT+1
    sec                     ; room to the ring end (a multiple of 16)
    lda #<AUD_BYTES
    sbc ad_pos
    sta ad_room
    lda #>AUD_BYTES
    sbc ad_pos+1
    bne .one                ; 256 or more: room for any piece
    lda JOBS+JT_ADP+J_CNT+1
    bne .two
    lda ad_room
    cmp JOBS+JT_ADP+J_CNT
    bcs .one
.two:
    sec
    lda JOBS+JT_ADP+J_CNT
    sbc ad_room
    sta ad_rest             ; what goes to the ring start
    lda ad_room
    sta JOBS+JT_ADP+J_CNT
    lda #0
    sta JOBS+JT_ADP+J_CNT+1
    jsr .go
    lda ad_room
    sta JOBS+JT_ADP+J_SRC
    lda ad_rest
    sta JOBS+JT_ADP+J_CNT
    lda #0
    sta ad_pos
    sta ad_pos+1
    jsr .go
    lda ad_rest
    sta ad_pos
    rts
.one:
    jsr .go
    clc
    lda ad_pos
    adc JOBS+JT_ADP+J_CNT
    sta ad_pos
    lda ad_pos+1
    adc JOBS+JT_ADP+J_CNT+1
    cmp #>AUD_BYTES
    bcc +
    lda #0                  ; exactly at the end: back to the start
+   sta ad_pos+1
    rts
.go:
    lda ad_pos
    sta JOBS+JT_ADP+J_DST
    clc
    lda ad_pos+1
    adc ad_base
    sta JOBS+JT_ADP+J_DST+1
    lda #JT_ADP
    sta $d705
    rts

; --- decode ad_len bytes (whole blocks) from ADP_IN into ADP_OUT; Y = bytes out
ad_decode:
    ldy #0
    ldz #0
ad_blk:
    lda (inp),z             ; header
    inz
    tax
    and #$f0
    sta ad_sh
    tza                     ; the block's codes end 4 bytes on
    clc
    adc #4
    sta ad_zend
    txa
    and #7
    asl
    tax
    jmp (ad_ptab,x)
ad_next:
    cpz ad_len
    bcc ad_blk
    ldz #0                  ; (the stream reader's lda [rp],z needs Z = 0)
    rts

ad_ptab:    !word ad_p0, ad_p1, ad_p2, ad_p3, ad_p4, ad_p5, ad_p6, ad_p7

; v = A (low byte, carry clear or set as needed) ... these macros finish a
; sample: .d and the output get the low byte from A, then the high byte
; from ad_t+1 + ad_w+1 with the carry
!macro AD_HI .d {
    sta .d
    sta ADP_OUT,y
    iny
    lda ad_t+1
    adc ad_w+1
    sta .d+1
    sta ADP_OUT,y
    iny
}

; ad_w = s1 + step (frees X)
!macro AD_W .s1 {
    clc
    lda ADP_DLO,x
    adc .s1
    sta ad_w
    lda ADP_DHI,x
    adc .s1+1
    sta ad_w+1
}

; X = d lo, A = d hi (d = s1 - s2)
!macro AD_D .s1, .s2 {
    sec
    lda .s1
    sbc .s2
    tax
    lda .s1+1
    sbc .s2+1
}

; one sample with predictor .p from s1 = .s1, s2 = .s2; the result replaces .s2.
; X = shift*16 + code.  d = s1 - s2, shifts are arithmetic:
; 0: 0  1: s1  2: s1+d  3: s1+d/2  4: s1+d/4  5: s1+d/2+d/4  6: s1-s1/8
; 7: s1+d/2-s2/8.  (Memory accesses cost 3-6 cycles, register ones 1.)
!macro AD_PRED .p, .s1, .s2 {
!if .p = 0 {
    lda ADP_DLO,x
    sta .s2
    sta ADP_OUT,y
    iny
    lda ADP_DHI,x
    sta .s2+1
    sta ADP_OUT,y
    iny
}
!if .p = 1 {
    clc
    lda ADP_DLO,x
    adc .s1
    sta .s2
    sta ADP_OUT,y
    iny
    lda ADP_DHI,x
    adc .s1+1
    sta .s2+1
    sta ADP_OUT,y
    iny
}
!if .p = 2 {
    +AD_W .s1
    +AD_D .s1, .s2
    sta ad_t+1
    txa
    clc
    adc ad_w
    +AD_HI .s2
}
!if .p = 3 {
    +AD_W .s1
    +AD_D .s1, .s2
    asr                     ; d / 2
    sta ad_t+1
    txa
    ror
    clc
    adc ad_w
    +AD_HI .s2
}
!if .p = 4 {
    +AD_W .s1
    +AD_D .s1, .s2
    asr                     ; d / 4
    sta ad_t+1
    txa
    ror
    tax
    asr ad_t+1
    txa
    ror
    clc
    adc ad_w
    +AD_HI .s2
}
!if .p = 5 {
    +AD_W .s1
    +AD_D .s1, .s2
    asr                     ; t = d / 2
    sta ad_u+1
    txa
    ror
    sta ad_u
    lda ad_u+1              ; d / 4
    asr
    sta ad_t+1
    lda ad_u
    ror
    clc                     ; + t
    adc ad_u
    sta ad_u
    lda ad_t+1
    adc ad_u+1
    sta ad_t+1
    clc                     ; + s1 + step
    lda ad_u
    adc ad_w
    +AD_HI .s2
}
!if .p = 6 {
    +AD_W .s1
    lda .s1                 ; s1 / 8
    sta ad_t
    lda .s1+1
    asr
    ror ad_t
    asr
    ror ad_t
    asr
    ror ad_t
    sta ad_t+1
    sec                     ; s1 + step - s1 / 8
    lda ad_w
    sbc ad_t
    sta .s2
    sta ADP_OUT,y
    iny
    lda ad_w+1
    sbc ad_t+1
    sta .s2+1
    sta ADP_OUT,y
    iny
}
!if .p = 7 {
    +AD_W .s1
    lda .s2                 ; u = s2 / 8
    sta ad_u
    lda .s2+1
    asr
    ror ad_u
    asr
    ror ad_u
    asr
    ror ad_u
    sta ad_u+1
    +AD_D .s1, .s2
    asr                     ; d / 2
    sta ad_t+1
    txa
    ror
    clc                     ; + s1 + step
    adc ad_w
    sta ad_t
    lda ad_t+1
    adc ad_w+1
    sta ad_t+1
    sec                     ; - u
    lda ad_t
    sbc ad_u
    sta .s2
    sta ADP_OUT,y
    iny
    lda ad_t+1
    sbc ad_u+1
    sta .s2+1
    sta ADP_OUT,y
    iny
}
}

; a block with predictor .p: 4 code bytes, two samples each (the newer
; sample alternates between ad_p and ad_q, so nothing is copied)
!macro AD_LOOP .p {
.again:
    lda (inp),z
    inz
    sta ad_cb
    lsr
    lsr
    lsr
    lsr
    ora ad_sh
    tax
    +AD_PRED .p, ad_p, ad_q
    lda ad_cb
    and #$0f
    ora ad_sh
    tax
    +AD_PRED .p, ad_q, ad_p
    cpz ad_zend
    lbne .again
    jmp ad_next
}

ad_p0:  +AD_LOOP 0
ad_p1:  +AD_LOOP 1
ad_p2:  +AD_LOOP 2
ad_p3:  +AD_LOOP 3
ad_p4:  +AD_LOOP 4
ad_p5:  +AD_LOOP 5
ad_p6:  +AD_LOOP 6
ad_p7:  +AD_LOOP 7

adp_end:
!if adp_end > XFER { !error "ADPCM decoder runs into the Hyppo transfer page" }

; steps: (code - 8) << shift, 16 bits, index shift*16 + code
* = ADP_DLO
!for .i, 0, 255 { !byte <((((.i & 15) - 8) << (.i >> 4)) & $ffff) }
!for .i, 0, 255 { !byte >((((.i & 15) - 8) << (.i >> 4)) & $ffff) }

; =============================================================================
; DMA job templates (page JOBS)
; =============================================================================
* = JOBS
!macro JOB .srcmb, .dstmb, .ten, .cmd, .srcbank, .dst, .dstbank {
    !byte $0b, $80, .srcmb, $81, .dstmb, $86, 0, .ten, $00
    !byte .cmd
    !word 0
    !word 0
    !byte .srcbank
    !word .dst
    !byte .dstbank
    !byte 0
    !word 0
}
    +JOB $00, $00, $06, $00, $00, $0000, $00      ; JT_COPY
    +JOB $00, $00, $06, $03, $00, $0000, $00      ; JT_FILL
    +JOB $00, $00, $07, $00, $00, $0000, $00      ; JT_MASK
    !byte $0b, $80, $ff, $81, $00, $86, 0, $06, $00   ; JT_SD: $FFD6E00 -> ring
    !byte $00
    !word 512
    !word $6e00
    !byte $0d
    !word 0
    !byte 0
    !byte 0
    !word 0
    +JOB $00, $ff, $06, $00, $00, $3100, $0d      ; JT_IO: ring -> palette
    !byte $0b, $80, $00, $81, $80, $86, 0, $06, $00   ; JT_ATTIC: base page -> $80xxxxx
    !byte $00
    !word 16
    !word BP + b_rec
    !byte $00
    !word 0
    !byte 0
    !byte 0
    !word 0
    +JOB $00, $00, $06, $03, $00, $0000, $00      ; JT_CLR
    !byte $0b, $80, $ff, $81, ATTIC_MB, $86, 0, $06, $00   ; JT_SDA: $FFD6E00 -> attic
    !byte $00
    !word 512
    !word $6e00
    !byte $0d
    !word 0
    !byte 0
    !byte 0
    !word 0
    +JOB ATTIC_MB, $00, $06, $00, $00, $0000, $00 ; JT_PUMP: attic -> ring
    +JOB $00, $80, $06, $00, $00, $0000, $00      ; JT_XFER
    !byte $0b, $80, $00, $81, $00, $86, 0, $06, $00   ; JT_ADP: ADP_OUT -> audio ring
    !byte $00
    !word 0
    !word ADP_OUT
    !byte $00
    !word 0
    !byte $01
    !byte 0
    !word 0
!if * > PROBES { !error "DMA job templates run into PROBES" }
