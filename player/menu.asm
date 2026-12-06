; =============================================================================
; Juggle65 menu: lists the .JGL files of an SD card folder and plays them.
;
; MIT licence (see LICENSE); the assembled menu may be shared with no
; conditions (see Licence in README.md).
;
; JUGGLE65.PRG, assembled by tools/export_players.py (jgl/player.py build_menu):
;   $2001-$5EFF  the Lossless player (juggle65.asm, UNIVERSAL=1: its BASIC line
;                is SYS $6000, so RUN opens the menu again after quitting it)
;   $6000-$7FFF  this menu, with its logo (tools/menu_logo.py -> menu_logo.bin)
;   $8000-$BEFF  the Cinema player (UNIVERSAL=1, CODEBOOK=1)
; At the first start both players go to attic RAM ($8002001, $8012001).  To
; play a file the menu copies the matching one to $2001, writes the file name
; and the loop setting into it and calls it.  The player returns here when a
; key stops it, at the end of the video (loop off) or after an error (its code
; at $5F5E).  It saves bank 0 above $6000 and puts it back, so the menu, its
; lists and settings are still here afterwards.
;
; The menu runs under BASIC's SYS memory map: RAM to $BFFF, the KERNAL at
; $E000, interrupts on, base page 0 (it uses no zero page itself).  It talks to
; Hyppo DOS for folders (opendir, readdir, chdir) and file headers.
; =============================================================================
!cpu m65

!ifndef FNAME_A { !error "assemble through tools/export_players.py (needs the players' addresses)" }
!ifndef FNAME_B { !error "FNAME_B missing" }

MENU    = $6000         ; this program
IMG_B   = $8000         ; the Cinema player inside the loaded PRG, until stashed
IMG_LEN = $3f00         ; a player image: $2001-$5F00 (whole pages)
PLAYER  = $2020         ; its entry
ERRC    = $5f5e         ; its error code (base page $5F00 + $5E)
XF      = $5f00         ; Hyppo transfer page: names and directory entries (Hyppo takes pages
                        ; $00-$7E; this is the player's base page, which it clears at its start;
                        ; ERRC is read before the menu uses XF again)
; work areas, over the Cinema image once it is in attic RAM
ENT     = $8000         ; directory entries, 64 bytes: type, name, zeros
MAXENT  = 224           ; (to $B7FF)
COMP    = $b800         ; path walk: names of the folders above the start, 64 bytes each
HBUF    = $ba00         ; the selected file's header (first 80 bytes)
PATH    = $bb00         ; the folder's path ("" = "/", or "/A/B"), zero-terminated
IDX     = $bc00         ; the entries in sorted order
NAMEBUF = $bd00         ; a folder name kept across a directory read
PALSAVE = $be00         ; BASIC's palette entries 0-$7F (red, green, blue: 3 x 128 bytes)
MAXDEPTH = 8
PATHMAX = 200

; Hyppo's directory entry (dos_dirent_struct in hyppo/main.asm)
D_CLU   = 78            ; first cluster, 4 bytes
D_SIZE  = 82            ; length, 4 bytes
D_ATTR  = 86            ; FAT attributes ($10: folder)

T_UP    = 0             ; entry types, also the sort order
T_DIR   = 1
T_FILE  = 2

P_RVSON = $12           ; PETSCII
P_RVSOFF = $92
P_CLR   = $93
P_HOME  = $13
P_UPPER = $8e
; the menu's colours: PETSCII colour codes whose palette entries the menu sets
; while it is on the screen (theme_on; theme_off puts BASIC's back)
P_TEXT  = $05           ; 1 white: file names, titles
P_GOLD  = $81           ; 8: the title and the selection bar
P_FOLDER = $9f          ; 3: folders
P_ERR   = $96           ; 10: messages
P_LINE  = $97           ; 11: the rule above the details
P_DIM   = $98           ; 12: path, keys
P_INFO  = $9b           ; 15: details
C_BG    = $3e           ; palette entries of the background and the border
C_BORDER = $3f
LOGO_X  = 272           ; the logo: four sprites (4-7), 64 x 64, right of the list
LOGO_Y  = 66            ; (VIC-II coordinates: text row 2)

CHROUT  = $ffd2
GETIN   = $ffe4
SCREEN  = $ffed
PLOT    = $fff0

!macro HYPPO .t {
    lda #.t
    sta $d640
    clv
    jsr dma_fix             ; (a trap may move the DMA list registers)
}

; DMA copy of .n bytes: (.smb, .sbk, .src) -> (.dmb, .dbk, .dst)
!macro COPY .smb, .sbk, .src, .dmb, .dbk, .dst, .n {
    lda #.smb
    sta j_smb
    lda #.sbk
    sta j_sbk
    lda #<.src
    sta j_src
    lda #>.src
    sta j_src+1
    lda #.dmb
    sta j_dmb
    lda #.dbk
    sta j_dbk
    lda #<.dst
    sta j_dst
    lda #>.dst
    sta j_dst+1
    lda #<.n
    sta j_cnt
    lda #>.n
    sta j_cnt+1
    jsr dma
}

; the address in rp -> the operand of the instruction at .at
!macro SETP .at {
    lda rp
    sta .at+1
    lda rp+1
    sta .at+2
}

; print the zero-terminated string at .s
!macro PRINT .s {
    lda #<.s
    ldy #>.s
    jsr puts
}

* = $2001
!binary "u0.prg",,2
!if * > MENU { !error "the Lossless player runs into the menu" }
!fill MENU - *, 0

; =============================================================================
; start (BANK 0: SYS $6000)
; =============================================================================
!zone start
menu:
    sei
    cld
    lda #0
    tab
    ldz #0
    tsx                     ; the way back must be the KERNAL's SYS trampoline
    lda $0101,x             ; (ROM 920413): the player restores the memory map
    cmp #$9c                ; the KERNAL keeps for it at $011C
    bne .rom
    lda $0102,x
    cmp #$03
    bne .rom
    ldx #11
-   lda $0386,x
    cmp tramp,x
    bne .rom
    dex
    bpl -
    lda #$47                ; MEGA65 I/O
    sta $d02f
    lda #$53
    sta $d02f
    lda $d701               ; BASIC's DMA list address, put back after every
    sta m_d701              ; DMA job and Hyppo trap
    lda $d702
    sta m_d702
    lda $d704
    sta m_d704
    cli
    lda stashed
    bne +
    jsr stash
+   jsr check_attic
    bcs +
    lda #<msg_reload
    ldy #>msg_reload
    jmp fail_basic
+   jsr screen_init
    jsr find_path
    jsr read_dir
    jmp main_loop
.rom:
    cli
    lda #<msg_rom
    ldy #>msg_rom
    ; fall through

fail_basic:                 ; message (A/Y) through the KERNAL, back to BASIC
    sta .p+1
    sty .p+2
    ldx #0
.p: lda $ffff,x
    beq +
    jsr CHROUT
    inx
    bne .p
+   lda #13
    jsr CHROUT
    rts                     ; (only from the top of the menu's stack)

; =============================================================================
; main loop.  It runs at the top of the menu's stack (no JSR around it), so
; the player finds the KERNAL's return address just above the menu's.
; =============================================================================
!zone loop
main_loop:
    jsr draw
    jsr getkey
    ldx #0
    stx msgp+1              ; a message stays until the next key
    cmp #$11                ; cursor down
    bne +
    lda sel
    inc
    cmp nent
    bcs main_loop
    sta sel
    jmp moved
+   cmp #$91                ; cursor up
    bne +
    lda sel
    beq main_loop
    dec sel
    jmp moved
+   cmp #$1d                ; cursor right: a page down
    bne +
    lda sel
    clc
    adc lrows
    bcs .last
    cmp nent
    bcc ++
.last:
    lda nent
    beq main_loop
    dec
++  sta sel
    jmp moved
+   cmp #$9d                ; cursor left: a page up
    bne +
    lda sel
    sec
    sbc lrows
    bcs ++
    lda #0
++  sta sel
    jmp moved
+   cmp #$13                ; home
    bne +
    lda #0
    sta sel
    jmp moved
+   cmp #$14                ; del, or the left-arrow key: the folder above
    beq .up
    cmp #$5f
    beq .up
    cmp #$4c                ; L: loop on/off
    beq .loop
    cmp #$cc
    beq .loop
    cmp #$56                ; V: switch the screen between PAL and NTSC
    beq .video
    cmp #$d6
    beq .video
    cmp #$51                ; Q, run/stop, escape: back to BASIC
    beq .quit
    cmp #$d1
    beq .quit
    cmp #$03
    beq .quit
    cmp #$1b
    beq .quit
    cmp #$0d
    beq .ret
    jmp main_loop

.loop:
    lda loop
    eor #$80
    sta loop
    jmp main_loop

.up:
    jsr leave
    jmp main_loop

.video:
    jsr toggle_mode
    jmp main_loop

.quit:
    lda $d06f               ; BASIC's PAL/NTSC back, if V changed it
    eor mode0
    bpl +
    lda mode0
    jsr set_mode
+   jsr theme_off
    lda fgcode
    jsr CHROUT
    lda #P_CLR
    jsr CHROUT
    jsr dma_fix
    rts                     ; to BASIC

.ret:
    lda nent
    bne +
    jmp main_loop
+   jsr sel_type
    cmp #T_UP
    bne +
    jsr leave
    jmp main_loop
+   cmp #T_DIR
    bne +
    jsr enter
    jmp main_loop
+   jsr ensure_info         ; a file: which player, if any
    lda icodec
    bpl +
    jsr info_msg
    jmp main_loop
+   jsr load_player
    bcs +
    lda #<msg_reload
    sta msgp
    lda #>msg_reload
    sta msgp+1
    jmp main_loop
+   jsr PLAYER              ; plays until a key, the end or an error
    jsr dma_fix
    jsr theme_apply
    lda ERRC
    beq +
    jsr err_msg
+   lda #P_CLR              ; (the player put the screen back; draw it afresh)
    jsr CHROUT
    jmp main_loop

moved:                      ; keep the selection on the screen
    lda sel
    cmp top
    bcs +
    sta top
    jmp main_loop
+   sec
    sbc top
    cmp lrows
    bcc +
    lda sel
    sec
    sbc lrows
    inc
    sta top
+   jmp main_loop

getkey:
-   jsr GETIN
    beq -
    rts

; =============================================================================
; the players in attic RAM
; =============================================================================
!zone attic
stash:                      ; first start: both players and a mark -> attic
    lda #<$2001
    ldy #>$2001
    jsr sum_img
    lda sum
    sta sum_a
    lda sum+1
    sta sum_a+1
    lda #<IMG_B
    ldy #>IMG_B
    jsr sum_img
    lda sum
    sta sum_b
    lda sum+1
    sta sum_b+1
    +COPY $00, $00, $2001, $80, $00, $2001, IMG_LEN
    +COPY $00, $00, IMG_B, $80, $01, $2001, IMG_LEN
    +COPY $00, $00, magic, $80, $02, $0000, 4
    lda #1
    sta stashed
    rts

check_attic:                ; C set: the mark is there
    +COPY $80, $02, $0000, $00, $00, XF, 4
    ldx #3
-   lda XF,x
    cmp magic,x
    bne +
    dex
    bpl -
    sec
    rts
+   clc
    rts

; sum (16 bits) of the IMG_LEN bytes from A/Y (low/high)
sum_img:
    sta .l+1
    sty .l+2
    lda #0
    sta sum
    sta sum+1
    ldy #>IMG_LEN
.pg:
    ldx #0
.l: lda $ffff,x
    clc
    adc sum
    sta sum
    bcc +
    inc sum+1
+   inx
    bne .l
    inc .l+2
    dey
    bne .pg
    rts

; the player for icodec -> $2001, with the selected file's name and the loop
; setting.  C clear: the copy is damaged (attic RAM overwritten since).
load_player:
    lda #$80
    sta j_smb
    lda icodec
    sta j_sbk
    lda #<$2001
    sta j_src
    sta j_dst
    lda #>$2001
    sta j_src+1
    sta j_dst+1
    lda #0
    sta j_dmb
    sta j_dbk
    lda #<IMG_LEN
    sta j_cnt
    lda #>IMG_LEN
    sta j_cnt+1
    jsr dma
    lda #<$2001
    ldy #>$2001
    jsr sum_img
    ldx icodec
    beq +
    ldx #2
+   lda sum
    cmp sum_a,x
    bne .bad
    lda sum+1
    cmp sum_a+1,x
    bne .bad
    lda icodec
    bne +
    lda #<FNAME_A
    ldy #>FNAME_A
    bra ++
+   lda #<FNAME_B
    ldy #>FNAME_B
++  sta .d+1
    sty .d+2
    jsr sel_rec
    inc rp                  ; (the name starts at byte 1)
    +SETP .s
    ldx #0                  ; fname: 63 name bytes, a 0; then uloop
.cp:
    cpx #63
    bcs +
.s: lda $ffff,x             ; (zero-padded in the entry)
    bra .st
+   bne +
    lda #0
    bra .st
+   lda loop
.st:
.d: sta $ffff,x
    inx
    cpx #65
    bne .cp
    sec
    rts
.bad:
    clc
    rts

; =============================================================================
; DMA
; =============================================================================
!zone dma
dma:                        ; run `job` (enhanced, F018B list)
    php
    sei
    lda #0
    sta $d702
    sta $d704
    lda #>job
    sta $d701
    lda #<job
    sta $d705
    jsr dma_fix
    plp
    rts

dma_fix:                    ; BASIC's DMA list address back (keeps A and C)
    pha
    lda m_d701
    sta $d701
    lda m_d702
    sta $d702
    lda m_d704
    sta $d704
    pla
    rts

; =============================================================================
; folders
; =============================================================================
!zone scan
; scan the current folder.  seek = 0: list it into ENT (nent, more).
; seek = 1: look for the folder whose first cluster is seek_clu; its name
; -> NAMEBUF (found = 1).  Both: cur_clu = this folder's cluster (from "."),
; has_up = 1 when it has "..".  C clear: the folder could not be read.
scan:
    lda #0
    sta nent
    sta more
    sta has_up
    sta found
    +HYPPO $12              ; opendir: the current folder
    bcs +
    rts
+   sta dfd
.next:
    ldx dfd
    ldy #>XF
    +HYPPO $14              ; readdir -> XF
    bcs +
    jmp .end
+   lda XF
    beq .next
    cmp #'.'
    bne .named
    lda XF+1
    bne +
    ldx #3                  ; ".": this folder's own cluster
-   lda XF+D_CLU,x
    sta cur_clu,x
    dex
    bpl -
    bra .next
+   cmp #'.'
    bne .next               ; ".NAME": hidden (macOS's ._ files)
    lda XF+2
    bne .next
    lda #1                  ; ".."
    sta has_up
    lda #T_UP
    jmp .add
.named:
    ldx #0                  ; X = length of the name
-   lda XF,x
    beq +
    inx
    cpx #64
    bne -
+   cpx #63
    bcs .next               ; too long for the player's name field
    lda XF+D_ATTR
    and #$10
    beq .file
    lda seek
    beq .dir
    ldx #3                  ; the folder we came up from?
-   lda XF+D_CLU,x
    cmp seek_clu,x
    bne .next
    dex
    bpl -
    ldx #63
-   lda XF,x
    sta NAMEBUF,x
    dex
    bpl -
    lda #1
    sta found
    jmp .next
.dir:
    lda #T_DIR
    bra .add
.file:
    lda seek
    bne .next2
    cpx #5                  ; NAME.JGL
    bcc .next2
    lda XF-4,x
    cmp #'.'
    bne .next2
    lda XF-3,x
    cmp #'J'
    bne .next2
    lda XF-2,x
    cmp #'G'
    bne .next2
    lda XF-1,x
    cmp #'L'
    bne .next2
    lda XF                  ; macOS's 4 KB "._NAME" files show as "_NAME~1"
    cmp #'_'                ; when long names are off
    bne +
    lda XF+D_SIZE
    ora XF+D_SIZE+2
    ora XF+D_SIZE+3
    bne +
    lda XF+D_SIZE+1
    cmp #$10
    beq .next2
+   lda #T_FILE
.add:
    ldx seek
    bne .next2
    ldx nent
    cpx #MAXENT
    bcc +
    lda #1
    sta more
.next2:
    jmp .next
+   jsr store_entry
    inc nent
    jmp .next
.end:
    ldx dfd
    +HYPPO $16              ; closedir
    sec
    rts

; XF's name -> entry nent, type A
store_entry:
    pha
    lda nent
    jsr rec_addr
    +SETP .w
    +SETP .w2
    pla
.w: sta $ffff
    ldx #1
-   lda XF-1,x
.w2:sta $ffff,x
    inx
    cpx #64
    bne -
    rts

; rp = ENT + A * 64
rec_addr:
    pha
    lsr
    lsr
    clc
    adc #>ENT
    sta rp+1
    pla
    and #3
    lsr
    ror
    ror
    sta rp
    rts

; rp = the selected entry, A = its type
sel_rec:
    ldx sel
    lda IDX,x
    jsr rec_addr
    rts
sel_type:
    jsr sel_rec
    +SETP .t
.t: lda $ffff
    rts

!zone sort
sort:                       ; IDX = 0 .. nent-1 in order: "..", folders, files, by name
    ldx #0
-   cpx nent
    beq +
    txa
    sta IDX,x
    inx
    bne -
+   lda #1
    sta .i
.outer:
    lda .i
    cmp nent
    bcs .done
    tax
    lda IDX,x
    sta .key
    stx .pos
.inner:
    ldx .pos
    beq .place
    lda IDX-1,x
    ldy .key
    jsr cmp_rec             ; C set: entry A sorts after entry Y
    bcc .place
    ldx .pos
    lda IDX-1,x
    sta IDX,x
    dec .pos
    bra .inner
.place:
    ldx .pos
    lda .key
    sta IDX,x
    inc .i
    bne .outer
.done:
    rts
.i:     !byte 0
.key:   !byte 0
.pos:   !byte 0

cmp_rec:                    ; C set when entry A > entry Y (type, then name)
    phy
    jsr rec_addr
    +SETP .a
    pla
    jsr rec_addr
    +SETP .b
    ldy #0
.a: lda $ffff,y
.b: cmp $ffff,y
    bne .ne
    cpy #0                  ; (byte 0 is the type: 0 is no end there)
    beq +
    cmp #0
    beq .eq
+   iny
    cpy #64
    bne .a
.eq:
    clc
.ne:
    rts

!zone dirs
read_dir:                   ; list and sort the current folder
    lda #0
    sta seek
    sta sel
    sta top
    sta info_ok
    jsr scan
    bcs +
    lda #<msg_dir
    sta msgp
    lda #>msg_dir
    sta msgp+1
+   jsr sort
    lda more
    beq +
    lda #<msg_more
    sta msgp
    lda #>msg_more
    sta msgp+1
+   rts

chdir_xf:                   ; into the folder named in XF; C set on success
    ldy #>XF
    +HYPPO $2e              ; setname
    bcc +
    +HYPPO $34              ; findfile
    bcc +
    +HYPPO $0c              ; chdir
+   rts

xf_dotdot:
    lda #'.'
    sta XF
    sta XF+1
    lda #0
    sta XF+2
    rts

enter:                      ; into the selected folder
    jsr sel_rec
    inc rp
    +SETP .n
    ldx #0
.n: lda $ffff,x
    sta XF,x
    inx
    cpx #64
    bne .n
    jsr chdir_xf
    bcs +
    lda #<msg_cd
    sta msgp
    lda #>msg_cd
    sta msgp+1
    rts
+   jsr path_push           ; (XF still holds the name)
    jmp read_dir

leave:                      ; up to the folder above, the one we left selected
    lda has_up
    bne +
    rts
+   jsr xf_dotdot
    jsr chdir_xf
    bcs +
    lda #<msg_cd
    sta msgp
    lda #>msg_cd
    sta msgp+1
    rts
+   jsr path_pop            ; -> NAMEBUF
    jsr read_dir
    lda NAMEBUF
    beq .none
    ldx #0
.try:
    cpx nent
    beq .none
    stx .k
    lda IDX,x
    jsr rec_addr
    +SETP .r
    inc rp
    +SETP .r2
.r: lda $ffff
    cmp #T_DIR
    bne .skip
    ldy #0
-   lda NAMEBUF,y
.r2:cmp $ffff,y
    bne .skip
    cmp #0
    beq .hit
    iny
    cpy #63
    bne -
.hit:
    lda .k
    sta sel
    sec
    sbc lrows
    bcc .none
    inc
    sta top
.none:
    rts
.skip:
    ldx .k
    inx
    bra .try
.k: !byte 0

; =============================================================================
; the path shown above the list
; =============================================================================
!zone path
find_path:                  ; walk up to the top to learn where we are, and back
    lda #0
    sta depth
    sta plen
    sta ovf
    sta PATH
.up:
    lda #0
    sta seek
    jsr scan
    bcc .top
    lda has_up
    beq .top
    lda depth
    cmp #MAXDEPTH
    bne +
    ldx #0                  ; deeper than this: "/..." and the names below
-   lda dots,x
    sta PATH,x
    beq .top
    inx
    stx plen
    bra -
+   ldx #3
-   lda cur_clu,x
    sta seek_clu,x
    dex
    bpl -
    jsr xf_dotdot
    jsr chdir_xf
    bcc .top                ; cannot go up: start from here
    lda #1
    sta seek
    jsr scan
    lda found
    bne +
    lda #'?'                ; the folder above does not list ours (a damaged
    sta PATH                ; card): stay up here
    lda #0
    sta PATH+1
    lda #1
    sta plen
    lda #0
    sta depth
    rts
+   lda depth               ; NAMEBUF -> COMP + depth * 64
    jsr comp_addr
    +SETP .c
    ldx #63
-   lda NAMEBUF,x
.c: sta $ffff,x
    dex
    bpl -
    inc depth
    jmp .up
.top:
    lda depth               ; back down, one name at a time
    bne +
    rts
+   dec depth
    lda depth
    jsr comp_addr
    +SETP .x
    ldx #63
.x: lda $ffff,x
    sta XF,x
    dex
    bpl .x
    jsr chdir_xf
    bcc .lost
    jsr path_push
    bra .top
.lost:
    lda #'?'
    sta PATH
    lda #0
    sta PATH+1
    lda #1
    sta plen
    rts

comp_addr:                  ; rp = COMP + A * 64
    pha
    lsr
    lsr
    clc
    adc #>COMP
    sta rp+1
    pla
    and #3
    lsr
    ror
    ror
    sta rp
    rts

path_push:                  ; append "/" and XF's name
    ldx #0
-   lda XF,x
    beq +
    inx
    bne -
+   txa
    sec                     ; (the "/")
    adc plen
    bcs .ovf
    cmp #PATHMAX
    bcs .ovf
    ldy plen
    lda #'/'
    sta PATH,y
    iny
    ldx #0
-   lda XF,x
    sta PATH,y
    beq +
    inx
    iny
    bra -
+   sty plen
    rts
.ovf:
    inc ovf
    rts

path_pop:                   ; drop the last name -> NAMEBUF (empty when unknown)
    lda #0
    sta NAMEBUF
    lda ovf
    beq +
    dec ovf
    rts
+   ldy plen
    beq .done
-   dey
    lda PATH,y
    cmp #'/'
    beq +
    cpy #0
    bne -
    rts                     ; ("?": nothing to drop)
+   sty .at
    ldx #0
    iny
-   lda PATH,y
    sta NAMEBUF,x
    beq +
    inx
    iny
    bra -
+   ldy .at
    lda #0
    sta PATH,y
    sty plen
.done:
    rts
.at: !byte 0

; =============================================================================
; the selected file's header
; =============================================================================
!zone info
ensure_info:                ; icodec etc. for the selected entry
    lda info_ok
    beq +
    lda info_for
    cmp sel
    bne +
    rts
+   lda sel
    sta info_for
    lda #1
    sta info_ok
    lda nent
    beq .none
    jsr sel_type
    cmp #T_FILE
    beq +
.none:
    lda #$ff
    sta icodec
    rts
+   jsr sel_rec
    inc rp
    +SETP .n
    ldx #0
.n: lda $ffff,x
    sta XF,x
    inx
    cpx #64
    bne .n
    ldy #>XF
    +HYPPO $2e              ; setname
    bcs +
.err1:
    jmp .err
+   +HYPPO $34              ; findfile
    bcc .err1
    +HYPPO $18              ; openfile
    bcc .err1
    sta ifd
    tax
    +HYPPO $1a              ; readfile: the first sector
    php
    bcc .close
    sei
    lda $d030
    sta .t30
    lda #$01                ; colour RAM off $DC00, so the sector buffer maps at $DE00
    trb $d030
    lda $d689
    and #$80
    sta .t89
    lda #$80                ; sector buffer: the SD card's
    tsb $d689
    lda #$81                ; mapped at $DE00
    sta $d680
    ldx #79
-   lda $de00,x
    sta HBUF,x
    dex
    bpl -
    lda #$82
    sta $d680
    lda #$80
    trb $d689
    lda .t89
    tsb $d689
    lda .t30
    sta $d030
    cli
.close:
    ldx ifd
    +HYPPO $20              ; closefile
    plp
    bcc .err
    ldx #3                  ; JUGL?
-   lda HBUF,x
    cmp magic_jgl,x
    bne .notjgl
    dex
    bpl -
    lda HBUF+4
    cmp #3
    bcc .lossless           ; versions 1 and 2
    bne .newer
    lda HBUF+75             ; version 3: the codec byte
    cmp #1
    beq +
    bcs .newer
.lossless:
    lda #0
+   sta icodec
    rts
.newer:
    lda #$82
    sta icodec
    rts
.notjgl:
    lda #$81
    sta icodec
    rts
.err:
    lda #$80
    sta icodec
    rts
.t30: !byte 0
.t89: !byte 0

info_msg:                   ; why the selected file cannot be played
    lda icodec
    and #$03
    asl
    tax
    lda imsgs,x
    sta msgp
    lda imsgs+1,x
    sta msgp+1
    rts

err_msg:                    ; the player's error code
    lda ERRC
    cmp #9
    bcc +
    lda #0
+   asl
    tax
    lda emsgs,x
    sta msgp
    lda emsgs+1,x
    sta msgp+1
    rts

; =============================================================================
; the screen (through the KERNAL: 40 or 80 columns, any number of rows)
; =============================================================================
!zone screen
screen_init:
    lda $d06f               ; BASIC's PAL/NTSC
    sta mode0
    lda #P_UPPER
    jsr CHROUT
    lda #P_HOME             ; (twice: no window)
    jsr CHROUT
    jsr CHROUT
    jsr SCREEN              ; (the C65 KERNAL: X, Y = the last column and row)
    stx width               ; (the last column stays empty: no scrolling)
    inx
    stx cols
    iny
    sty rows
    tya
    sec
    sbc #7
    sta lrows
    lda cols                ; list rows beside the logo end at 3/4 of the width
    lsr
    lsr
    sta llim
    lda cols
    sec
    sbc llim
    dec
    sta llim
    ldx #2                  ; the logo covers text rows 2-9 (4-19 with 50 rows)
    ldy #9
    lda rows
    cmp #31
    bcc +
    ldx #4
    ldy #19
+   stx ztop
    sty zbot
    lda #' '                ; BASIC's text colour: print a space, read its colour
    jsr CHROUT
    lda $d064
    sta j_src
    lda $d065
    sta j_src+1
    lda #$ff
    sta j_smb
    lda #$08
    sta j_sbk
    lda #0
    sta j_dmb
    sta j_dbk
    lda #<tmp
    sta j_dst
    lda #>tmp
    sta j_dst+1
    lda #1
    sta j_cnt
    lda #0
    sta j_cnt+1
    jsr dma
    lda tmp
    and #$0f
    tax
    lda colcodes,x
    sta fgcode
    jsr theme_on
    lda #P_CLR
    jmp CHROUT

; the menu's colours and logo on, with what they replace saved
theme_on:
    ldx #NVREGS-1           ; the VIC registers the menu changes
-   ldy vregs,x
    lda $d000,y
    sta vsave,x
    dex
    bpl -
    lda $d070               ; edit the text palette bank, and show sprites from it
    and #$30                ; (BTPALSEL)
    sta .b
    asl
    asl
    ora .b                  ; MAPEDPAL = BTPALSEL
    sta .b2
    lda .b
    lsr
    lsr
    ora .b2                 ; SPRPALSEL = BTPALSEL
    sta .b2
    lda $d070
    and #$03
    ora .b2
    sta $d070
    ldx #$7f                ; BASIC's entries 0-$7F
-   lda $d100,x
    sta PALSAVE,x
    lda $d200,x
    sta PALSAVE+$80,x
    lda $d300,x
    sta PALSAVE+$100,x
    dex
    bpl -
    ; fall through
; set the colours and the logo (again after a video: the player puts the VIC
; registers back through the hot registers, which resets the sprite pointer
; address)
theme_apply:
    ldx #0                  ; the menu's colours
-   ldy theme,x
    lda theme+1,x
    sta $d100,y
    lda theme+2,x
    sta $d200,y
    lda theme+3,x
    sta $d300,y
    inx
    inx
    inx
    inx
    cpx #NTHEME*4
    bne -
    ldx #63                 ; the logo's: sprite n uses entries n*16 to n*16+15
-   lda logo_pal,x
    sta $d140,x
    lda logo_pal+64,x
    sta $d240,x
    lda logo_pal+128,x
    sta $d340,x
    dex
    bpl -
    lda #C_BORDER
    sta $d020
    lda #C_BG
    sta $d021
    lda #<sprptr            ; the logo: sprites 4-7, 16 colours, 16 x 64 each
    sta $d06c
    lda #>sprptr
    sta $d06d
    lda #$80                ; (bank 0, 16-bit sprite pointers)
    sta $d06e
    lda #$f0
    tsb $d06b               ; 16 colours
    tsb $d057               ; 8 bytes a row: 16 pixels in 16-colour mode
    tsb $d055               ; extended height
    tsb $d010               ; x bit 8
    trb $d01c
    trb $d017
    trb $d01d
    trb $d01b               ; in front of the text
    trb $d04b               ; no bitplane modify
    trb $d04f               ; no tiling
    trb $d05f               ; x bit 9
    lda #64
    sta $d056
    ldx #7
-   lda sprpos,x
    sta $d008,x
    dex
    bpl -
    lda #0                  ; pixel value 0 is transparent
    sta $d02b
    sta $d02c
    sta $d02d
    sta $d02e
    lda #$f0
    tsb $d015
    rts
.b:  !byte 0
.b2: !byte 0

; V: the other display standard.  Switching here, while the list is on the
; screen, lets the monitor catch up before a video starts: the player then
; finds the machine in the video's standard already and does not switch.
toggle_mode:
    lda $d06f
    eor #$80
    and #$80                ; the other standard
    sta .other
    lda mode0               ; BASIC's own value when it was that one
    and #$80
    cmp .other
    bne +
    lda mode0
    bra ++
+   lda .other
    beq ++                  ; PAL: $00
    lda #$87                ; NTSC: $87 (both as the freezer's V sets them)
++  jsr set_mode
    jmp theme_apply         ; (the logo's sprites again)
.other: !byte 0

; $D06F = A, with the borders, text position, sprite Y adjustment and CIA
; time-of-day rate of that standard, as the freezer's video switch sets them;
; the row length ($D058) is kept (writing $D06F resets it, says Hyppo)
set_mode:
    sta .val
    lda $d058
    sta .step
    lda $d059
    sta .step+1
    lda .val
    sta $d06f
    bmi .ntsc
    lda #$00
    sta $d072
    lda #$68
    sta $d048
    sta $d04e
    lda #$f8
    sta $d04a
    lda #$80                ; time of day at 50 Hz
    tsb $dc0e
    tsb $dd0e
    bra .common
.ntsc:
    lda #$18
    sta $d072
    lda #$2a
    sta $d048
    sta $d04e
    lda #$b9
    sta $d04a
    lda #$80                ; at 60 Hz
    trb $dc0e
    trb $dd0e
.common:
    lda $d049
    and #$f0
    sta $d049
    lda $d04b
    and #$f0
    ora #$01
    sta $d04b
    lda $d04f
    and #$f0
    sta $d04f
    lda .step
    sta $d058
    lda .step+1
    sta $d059
    rts
.val:  !byte 0
.step: !word 0

theme_off:                  ; BASIC's colours, palette and sprites back
    lda #$f0
    trb $d015
    ldx #$7f                ; (still editing the text palette bank)
-   lda PALSAVE,x
    sta $d100,x
    lda PALSAVE+$80,x
    sta $d200,x
    lda PALSAVE+$100,x
    sta $d300,x
    dex
    bpl -
    ldx #NVREGS-1           ; $D070 last
-   ldy vregs,x
    lda vsave,x
    sta $d000,y
    dex
    bpl -
    rts

draw:
    jsr ensure_info
    ldx #0                  ; the title
    jsr line_begin
    lda #P_GOLD
    jsr ctl
    +PRINT txt_title
    lda #P_DIM
    jsr ctl
    +PRINT txt_sub
-   lda col                 ; the settings, right-aligned (14 characters)
    clc
    adc #14
    cmp width
    bcs +
    lda #' '
    jsr out
    bra -
+   +PRINT txt_loop
    bit loop
    bmi +
    +PRINT txt_off
    bra ++
+   +PRINT txt_on
++  lda #P_INFO
    jsr ctl
    bit $d06f
    bmi +
    +PRINT txt_pal2
    bra ++
+   +PRINT txt_ntsc2
++  jsr line_end
    ldx #1                  ; the folder
    jsr line_begin
    lda #P_DIM
    jsr ctl
    jsr print_path
    jsr line_end
    lda #0                  ; the list
    sta .r
.row:
    lda .r
    cmp lrows
    bcc +
    jmp .list_done
+
    clc
    adc #2
    sta .sr
    tax
    jsr line_begin
    lda .sr                 ; beside the logo: a shorter line
    cmp ztop
    bcc +
    lda zbot
    cmp .sr
    bcc +
    lda llim
    sta lim
+   lda .r
    clc
    adc top
    bcs .blank
    cmp nent
    bcs .blank
    sta .i
    tax
    lda IDX,x
    jsr rec_addr
    +SETP .t
    +SETP .nm
.t: lda $ffff
    sta .ty
    lda .i
    cmp sel
    bne +
    lda #P_RVSON            ; the selection: a gold bar
    jsr ctl
    lda #P_GOLD
    jsr ctl
    bra ++
+   lda .ty
    cmp #T_FILE
    beq ++
    lda #P_FOLDER
    jsr ctl
++  lda #' '
    jsr out
    ldx #1
.nm:lda $ffff,x
    beq +
    phx
    jsr outn
    plx
    inx
    cpx #64
    bne .nm
+   lda .ty
    cmp #T_DIR
    bne +
    lda #'/'
    jsr out
+   jmp .next
.blank:
    lda .r
    bne .next
    lda nent
    bne .next
    lda #P_DIM
    jsr ctl
    +PRINT txt_empty
.next:
    jsr line_end
    inc .r
    jmp .row
.list_done:
    lda rows                ; a line
    sec
    sbc #5
    tax
    jsr line_begin
    lda #P_LINE
    jsr ctl
-   lda col
    cmp lim
    bcs +
    lda #$c0
    jsr out
    bra -
+   jsr line_end
    jsr draw_info
    lda rows                ; keys, or a message
    dec
    tax
    jsr line_begin
    lda msgp+1
    beq +
    lda #P_ERR
    jsr ctl
    lda msgp
    ldy msgp+1
    jsr puts
    jmp line_end
+   lda #P_DIM
    jsr ctl
    lda cols
    cmp #60
    bcc +
    +PRINT txt_keys80
    jmp line_end
+   +PRINT txt_keys40
    jmp line_end
.r:  !byte 0
.i:  !byte 0
.ty: !byte 0
.sr: !byte 0

draw_info:                  ; three lines about the selected entry
    lda rows
    sec
    sbc #4
    tax
    jsr line_begin
    lda nent
    bne +
    jmp .blank3
+   jsr sel_type
    cmp #T_FILE
    beq .file
    cmp #T_UP
    bne +
    +PRINT txt_parent
    jmp .blank3
+   +PRINT txt_folder
    jmp .blank3
.file:
    lda icodec
    bpl .good
    and #$03
    asl
    tax
    lda imsgs,x
    ldy imsgs+1,x
    jsr puts
    jmp .blank3
.good:
    ldx #0                  ; the title
-   lda HBUF+43,x
    beq +
    phx
    jsr outn
    plx
    inx
    cpx #24
    bne -
+   jsr line_end
    lda rows
    sec
    sbc #3
    tax
    jsr line_begin
    lda #P_INFO
    jsr ctl
    jsr print_length
    +PRINT txt_gap
    jsr print_fps
    lda HBUF+5              ; the video's standard: coral when the screen
    and #$20                ; is in the other one (V switches it)
    beq .notn
    bit $d06f
    bmi +
    lda #P_ERR
    jsr ctl
+   +PRINT txt_ntsc
    lda #P_INFO
    jsr ctl
.notn:
    lda HBUF+5
    and #$40
    beq .notp
    bit $d06f
    bpl +
    lda #P_ERR
    jsr ctl
+   +PRINT txt_pal
    lda #P_INFO
    jsr ctl
.notp:
    +PRINT txt_gap
    lda icodec
    beq +
    +PRINT txt_cinema
    bra ++
+   +PRINT txt_lossless
++  jsr line_end
    lda rows
    sec
    sbc #2
    tax
    jsr line_begin
    lda #P_INFO
    jsr ctl
    jsr print_sound
    jmp line_end
.blank3:
    jsr line_end
    lda rows
    sec
    sbc #3
    tax
    jsr line_begin
    jsr line_end
    lda rows
    sec
    sbc #2
    tax
    jsr line_begin
    jmp line_end

print_path:
    lda plen
    bne +
    lda #'/'
    jmp out
+   lda lim                 ; the end of it, when it is too long
    sec
    sbc #3
    sta .w
    lda plen
    cmp .w
    bcc .all
    sec
    sbc .w
    sta .from
    lda #'.'
    jsr out
    jsr out
    jsr out
    ldx .from
    bra .p
.all:
    ldx #0
.p: lda PATH,x
    beq +
    phx
    jsr outn
    plx
    inx
    bne .p
+   rts
.w:    !byte 0
.from: !byte 0

line_begin:                 ; cursor to row X, column 0, normal text colour
    clc
    ldy #0
    jsr PLOT
    lda #0
    sta col
    lda width
    sta lim
    lda #P_RVSOFF
    jsr CHROUT
    lda #P_TEXT
    jmp CHROUT

line_end:                   ; spaces to the last usable column
-   lda col
    cmp lim
    bcs +
    lda #' '
    jsr out
    bra -
+   lda #P_RVSOFF
    jmp CHROUT

ctl = CHROUT                ; a control code (no column)

out:                        ; a character, if the line has room
    ldx col
    cpx lim
    bcs +
    inc col
    jmp CHROUT
+   rts

outn:                       ; an ASCII character from a name or title
    cmp #$61
    bcc +
    cmp #$7b
    bcs .odd
    sec
    sbc #$20                ; a-z: PETSCII shows A-Z at $41-$5A
    jmp out
+   cmp #$5f
    bne +
    lda #$a4                ; "_"
    jmp out
+   cmp #$20
    bcc .odd
    cmp #$22                ; '"' would start the editor's quote mode
    beq .odd
    jmp out
.odd:
    lda #'?'
    jmp out

puts:                       ; the string at A/Y (PETSCII, zero-terminated)
    sta .s+1
    sty .s+2
    ldy #0
.s: lda $ffff,y
    beq +
    phy
    jsr out
    ply
    iny
    bne .s
+   rts

; =============================================================================
; numbers (the hardware multiplier and divider)
; =============================================================================
!zone num
MULA = $d770
MULB = $d774
MULO = $d778
DIVQ = $d76c                ; whole part of MULA / MULB

math_wait:
-   lda $d70f
    and #$c0
    bne -
    rts

set_b16:                    ; MULB = A/Y
    sta MULB
    sty MULB+1
    lda #0
    sta MULB+2
    sta MULB+3
    jmp math_wait

print_length:               ; frames * den / num seconds, as M:SS
    lda HBUF+6
    ora HBUF+7
    bne +
    rts
+   ldx #3
-   lda HBUF+10,x
    sta MULA,x
    dex
    bpl -
    lda HBUF+8
    ldy HBUF+9
    jsr set_b16
    ldx #3
-   lda MULO,x
    sta tmp,x
    dex
    bpl -
    ldx #3
-   lda tmp,x
    sta MULA,x
    dex
    bpl -
    lda HBUF+6
    ldy HBUF+7
    jsr set_b16
    lda DIVQ
    sta .s
    lda DIVQ+1
    sta .s+1
    lda .s                  ; minutes
    sta MULA
    lda .s+1
    sta MULA+1
    lda #0
    sta MULA+2
    sta MULA+3
    lda #60
    ldy #0
    jsr set_b16
    lda DIVQ
    sta .m
    lda DIVQ+1
    sta .m+1
    lda .m                  ; seconds: s - m * 60
    sta MULA
    lda .m+1
    sta MULA+1
    lda #60
    ldy #0
    jsr set_b16
    lda .s
    sec
    sbc MULO
    sta .s
    lda .m
    ldy .m+1
    jsr print_u16
    lda #':'
    jsr out
    lda .s
    jmp print_2d
.s: !word 0
.m: !word 0

print_fps:                  ; num / den with two decimals when it has them
    lda HBUF+8
    ora HBUF+9
    bne +
    rts
+   lda HBUF+6              ; (num * 100 + den / 2) / den
    sta MULA
    lda HBUF+7
    sta MULA+1
    lda #0
    sta MULA+2
    sta MULA+3
    lda #100
    ldy #0
    jsr set_b16
    ldx #2                  ; (MULO follows MULA at once: copy it out first)
-   lda MULO,x
    sta tmp,x
    dex
    bpl -
    lda HBUF+9
    lsr
    sta .h
    lda HBUF+8
    ror
    clc
    adc tmp
    sta MULA
    lda .h
    adc tmp+1
    sta MULA+1
    lda tmp+2
    adc #0
    sta MULA+2
    lda #0
    sta MULA+3
    lda HBUF+8
    ldy HBUF+9
    jsr set_b16
    lda DIVQ
    sta .f
    lda DIVQ+1
    sta .f+1
    lda .f                  ; whole frames: f / 100
    sta MULA
    lda .f+1
    sta MULA+1
    lda #0
    sta MULA+2
    sta MULA+3
    lda #100
    ldy #0
    jsr set_b16
    lda DIVQ
    sta .w
    ldy DIVQ+1
    jsr print_u16
    lda .w                  ; hundredths: f - w * 100
    sta MULA
    lda #0
    sta MULA+1
    lda #100
    ldy #0
    jsr set_b16
    lda .f
    sec
    sbc MULO
    beq +
    pha
    lda #'.'
    jsr out
    pla
    jsr print_2d
+   +PRINT txt_fps
    rts
.f: !word 0
.w: !byte 0
.h: !byte 0

print_sound:
    lda HBUF+5
    and #$01
    bne .pcm
    lda HBUF+5
    and #$08
    beq +
    +PRINT txt_sid
    rts
+   +PRINT txt_silent
    rts
.pcm:
    lda HBUF+5
    bpl +
    +PRINT txt_adpcm
    bra ++
+   and #$04
    beq +
    +PRINT txt_16
    bra ++
+   +PRINT txt_8
++  lda HBUF+5
    and #$02
    beq +
    +PRINT txt_stereo
    bra ++
+   +PRINT txt_mono
++  ldx #3                  ; (rate + 500) / 1000 kHz
    lda HBUF+14
    clc
    adc #<500
    sta MULA
    lda HBUF+15
    adc #>500
    sta MULA+1
    lda HBUF+16
    adc #0
    sta MULA+2
    lda HBUF+17
    adc #0
    sta MULA+3
    lda #<1000
    ldy #>1000
    jsr set_b16
    lda DIVQ
    ldy DIVQ+1
    jsr print_u16
    +PRINT txt_khz
    rts

print_2d:                   ; A (0-99) as two digits
    ldx #'0'
-   cmp #10
    bcc +
    sbc #10
    inx
    bra -
+   pha
    txa
    jsr out
    pla
    ora #'0'
    jmp out

print_u16:                  ; A/Y in decimal
    sta .v
    sty .v+1
    lda #0
    sta .lead
    ldx #0
.digit:
    ldy #'0'
-   lda .v                  ; subtract the power of ten while it fits
    sec
    sbc pow10,x
    sta .t
    lda .v+1
    sbc pow10+1,x
    bcc +
    sta .v+1
    lda .t
    sta .v
    iny
    bra -
+   cpx #8                  ; (the units digit always shows)
    beq .show
    cpy #'0'
    bne .show
    lda .lead
    beq .skip
.show:
    phx
    tya
    jsr out
    plx
    lda #1
    sta .lead
.skip:
    inx
    inx
    cpx #10
    bne .digit
    rts
.v:    !word 0
.t:    !byte 0
.lead: !byte 0
pow10: !word 10000, 1000, 100, 10, 1

; =============================================================================
; data
; =============================================================================
tramp:      !byte $42, $42, $8d, $1c, $01, $60   ; $0386: stq $011c / rts
            !byte $42, $42, $ad, $1c, $01, $5c   ; $038c: ldq $011c / map
magic:      !text "J65M"
magic_jgl:  !text "JUGL"
dots:       !text "/...", 0
colcodes:   !byte $90, $05, $1c, $9f, $9c, $1e, $1f, $9e
            !byte $81, $95, $96, $97, $98, $99, $9a, $9b

txt_title:  !pet " juggle65", 0
txt_sub:    !pet "  video player", 0
txt_empty:  !pet " (no videos or folders here)", 0
txt_keys40: !pet "return:play del:up l:loop v:mode q:quit", 0
txt_keys80: !pet "return:play  del:folder above  l:loop on/off  v:switch pal/ntsc  q:quit", 0
txt_loop:   !pet "loop ", 0
txt_on:     !pet "on ", 0
txt_off:    !pet "off", 0
txt_pal2:   !pet "  pal ", 0
txt_ntsc2:  !pet "  ntsc", 0
txt_parent: !pet "the folder above", 0
txt_folder: !pet "a folder", 0
txt_gap:    !pet "  ", 0
txt_ntsc:   !pet " ntsc", 0
txt_pal:    !pet " pal", 0
txt_fps:    !pet " fps", 0
txt_cinema: !pet "cinema", 0
txt_lossless: !pet "lossless", 0
txt_sid:    !pet "sid music", 0
txt_silent: !pet "no sound", 0
txt_adpcm:  !pet "adpcm ", 0
txt_16:     !pet "16-bit ", 0
txt_8:      !pet "8-bit ", 0
txt_stereo: !pet "stereo ", 0
txt_mono:   !pet "mono ", 0
txt_khz:    !pet " khz", 0

msg_rom:    !pet "juggle65: the menu needs rom 920413. use the player made for each video.", 0
msg_reload: !pet "juggle65: please load juggle65 again.", 0
msg_dir:    !pet "cannot read this folder", 0
msg_more:   !pet "only the first 224 entries are shown", 0
msg_cd:     !pet "cannot open that folder", 0

imsgs:      !word im0, im1, im2, im0
im0:        !pet "cannot read this file", 0
im1:        !pet "not a juggle65 video", 0
im2:        !pet "made by a newer juggle65", 0

emsgs:      !word em0, em1, em2, em3, em4, em5, em6, em7, em8
em0:        !pet "error", 0
em1:        !pet "bad file name", 0
em2:        !pet "video file not found", 0
em3:        !pet "cannot read the video file", 0
em4:        !pet "not a juggle65 file, or too new", 0
em5:        !pet "cannot locate the file on the sd card", 0
em6:        !pet "file too fragmented (copy it again)", 0
em7:        !pet "sd card read error", 0
em8:        !pet "file shorter than its header says", 0

; variables (kept while a video plays: the player puts bank 0 above $6000 back)
stashed:    !byte 0         ; the players are in attic RAM
sum_a:      !word 0         ; their sums
sum_b:      !word 0
sum:        !word 0
m_d701:     !byte 0         ; BASIC's DMA list address
m_d702:     !byte 0
m_d704:     !byte 0
cols:       !byte 0
rows:       !byte 0
width:      !byte 0         ; cols - 1
lim:        !byte 0         ; this line's last usable column
llim:       !byte 0         ; ... beside the logo
ztop:       !byte 0         ; text rows the logo covers
zbot:       !byte 0
lrows:      !byte 0         ; rows of the list
col:        !byte 0
fgcode:     !byte $05       ; PETSCII code of BASIC's text colour
mode0:      !byte 0         ; BASIC's $D06F (PAL/NTSC)
loop:       !byte 0         ; $80: start the video again at its end
nent:       !byte 0
sel:        !byte 0
top:        !byte 0
more:       !byte 0
has_up:     !byte 0
found:      !byte 0
seek:       !byte 0
cur_clu:    !32 0
seek_clu:   !32 0
depth:      !byte 0
plen:       !byte 0
ovf:        !byte 0
dfd:        !byte 0
ifd:        !byte 0
info_ok:    !byte 0
info_for:   !byte 0
icodec:     !byte $ff       ; 0 Lossless, 1 Cinema; $80 unreadable, $81 not a
                            ; Juggle65 file, $82 newer, $FF not a file
msgp:       !word 0         ; a message for the bottom line (high byte 0: none)
rp:         !word 0
tmp:        !32 0

job:        !byte $0b, $80  ; enhanced job: F018B list, source MB
j_smb:      !byte 0
            !byte $81       ; destination MB
j_dmb:      !byte 0
            !byte $00       ; end of options
            !byte $00       ; copy
j_cnt:      !word 0
j_src:      !word 0
j_sbk:      !byte 0
j_dst:      !word 0
j_dbk:      !byte 0
            !byte 0         ; command high byte
            !word 0         ; modulo

; the menu's colours (palette entry, red, green, blue; nybbles swapped as the
; palette registers want them)
!macro PAL .i, .r, .g, .b {
    !byte .i, ((.r & 15) << 4) | (.r >> 4), ((.g & 15) << 4) | (.g >> 4), ((.b & 15) << 4) | (.b >> 4)
}
theme:
    +PAL 3, 150, 200, 255       ; folders: sky blue
    +PAL 8, 242, 180, 62        ; title, selection: gold
    +PAL 10, 255, 122, 104      ; messages: coral
    +PAL 11, 52, 78, 140        ; the rule
    +PAL 12, 138, 154, 196      ; path and keys
    +PAL 15, 186, 196, 222      ; details
    +PAL C_BG, 16, 30, 82       ; background: deep blue (tools/menu_logo.py BG)
    +PAL C_BORDER, 10, 18, 54   ; border: darker
theme_end:
NTHEME = (theme_end - theme) / 4

; VIC registers the menu changes ($D070 first: put back last)
vregs:      !byte $70, $08, $09, $0a, $0b, $0c, $0d, $0e, $0f, $10, $15, $17, $1b, $1c
            !byte $1d, $20, $21, $2b, $2c, $2d, $2e, $4b, $4f, $55, $56, $57, $5f, $6b
            !byte $6c, $6d, $6e
vregs_end:
NVREGS = vregs_end - vregs
vsave:      !fill NVREGS, 0
sprpos:     !byte <(LOGO_X), LOGO_Y, <(LOGO_X + 16), LOGO_Y
            !byte <(LOGO_X + 32), LOGO_Y, <(LOGO_X + 48), LOGO_Y
            !align 15, 0    ; (the VIC ignores the table address's low 4 bits)
sprptr:     !word 0, 0, 0, 0
            !word logo / 64, (logo + 512) / 64, (logo + 1024) / 64, (logo + 1536) / 64

            !align 63, 0
logo:       !binary "menu_logo.bin"     ; 4 sprites of 16 x 64, then their palettes
logo_pal = logo + 2048

!if * > IMG_B { !error "the menu runs into the Cinema player" }
!fill IMG_B - *, 0
!binary "u1.prg",,2
!if * > IMG_B + IMG_LEN { !error "the Cinema player is too long" }
