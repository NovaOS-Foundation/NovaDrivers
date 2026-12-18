ENTRY(_start)
/* v0.25.2 : exécutable statique relogeable (static-pie), chargé par le noyau
   à une base tirée au hasard. Les cibles de relocation (.data.rel.ro, .got)
   sont dans le segment inscriptible : le noyau refuse toute relocation dans
   un segment exécutable ou en lecture seule. */
PHDRS {
  text PT_LOAD FLAGS(5);
  ro PT_LOAD FLAGS(4);
  rw PT_LOAD FLAGS(6);
  dynamic PT_DYNAMIC FLAGS(6);
  stack PT_GNU_STACK FLAGS(6);
}
SECTIONS {
  . = DEFINED(NOVA_BASE_FIXE) ? NOVA_BASE_FIXE : 0x10000;
  .text : { KEEP(*(.text.demo)) *(.text .text.*) } :text
  . = ALIGN(4096);
  .rodata : { *(.rodata .rodata.*) } :ro
  .dynsym : { *(.dynsym) } :ro
  .dynstr : { *(.dynstr) } :ro
  .gnu.hash : { *(.gnu.hash) } :ro
  .hash : { *(.hash) } :ro
  .rela.dyn : { *(.rela.dyn .rela.*) } :ro
  . = ALIGN(4096);
  .data.rel.ro : { *(.data.rel.ro .data.rel.ro.* .got .got.*) } :rw
  .dynamic : { *(.dynamic) } :rw :dynamic
  .data : { *(.data .data.*) } :rw
  .bss (NOLOAD) : { *(.bss .bss.* COMMON) } :rw
  .stack_reserve (NOLOAD) : { . += 64K; } :stack
  /DISCARD/ : { *(.eh_frame* .note* .comment .interp) }
}
