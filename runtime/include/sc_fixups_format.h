/*
 * sc_fixups_format.h — layout binário de `fixups.bin` (formato SCFX, versão 1).
 *
 * Fonte única do carregador de D3 (sc-runtime e sc-oracle): o C/C++ nunca interpreta Mach-O,
 * só este arquivo, gerado por `sc-analyze index` (crates/sc-analyze/src/fixups_bin.rs).
 * Este header e o módulo Rust precisam mudar juntos; o teste `header_c_sincronizado` do
 * sc-analyze compila este arquivo com os tamanhos/offsets do lado Rust.
 *
 * Regras gerais
 *  - Little-endian, sem padding implícito (todos os campos têm offset explícito abaixo).
 *  - O arquivo começa com ScfxHeader (240 B). Cada tabela começa em offset múltiplo de 8 e o
 *    arquivo é preenchido com zeros até múltiplo de 8: um buffer alinhado a 8 (ex.: `mmap`) pode
 *    ser lido por cast direto das structs.
 *  - Todo "offset de imagem" é relativo a `image_base` (vmaddr de __TEXT, 0x100000000). O
 *    endereço host é `base_host + offset`, com `slide = base_host - image_base`.
 *  - Strings: tabela SCFX_TABLE_STRINGS, cada string terminada em NUL; `name_off`/`name_len`
 *    apontam para os bytes sem o NUL.
 *
 * Tabelas (ScfxHeader.tables[i], na ordem de ScfxTableId)
 *   0 SEGMENTS        ScfxSegment  64 B   __TEXT e __DATA, na ordem dos load commands
 *   1 REBASES         ScfxRebase   16 B   offset crescente
 *   2 BINDS           ScfxBind     24 B   binds normais (kind = 0), offset crescente
 *   3 LAZY_BINDS      ScfxBind     24 B   lazy binds (kind = 1), offset crescente
 *   4 WEAK_BINDS      ScfxWeakBind 32 B   só auditoria: o carregador NÃO aplica (D3)
 *   5 IMPORTS         ScfxImport   24 B   indexada por id (id == índice; ordem por nome)
 *   6 INIT_FUNCS      uint64_t      8 B   offsets de imagem, ordem de __DATA,__mod_init_func
 *   7 UNALIGNED_FUNCS uint64_t      8 B   offsets de imagem com (addr & 0xF) != 0, crescente
 *   8 STRINGS         uint8_t       1 B   count = tamanho em bytes
 *
 * Carga (D3)
 *  1. Reservar `image_span + import_region_size` bytes (sem MAP_FIXED). Faixa de imports em
 *     [base_host + import_region_offset, + import_region_size): import de função `id` ocupa o
 *     slot `synth_offset` (16 B); os `import_dlsym_slots` slots seguintes servem ao `dlsym`.
 *  2. Para cada segmento: copiar `filesize` bytes de `fileoff` do binário para
 *     `base_host + (vmaddr - image_base)`; o resto até `vmsize` é zero. __TEXT (is_text = 1) fica
 *     PROT_READ no runtime e PROT_READ|PROT_EXEC no oráculo (D9).
 *  3. Rebases: `*(uint64_t*)(base_host + offset) += slide` (kind 1 = REBASE_TYPE_POINTER).
 *  4. Binds e lazy binds, depois dos rebases:
 *       `*(uint64_t*)(base_host + offset) = resolve(imports[import_id]) + addend`
 *     resolve(): função → `base_host + synth_offset`; dado (is_data = 1, synth_offset = -1) →
 *     endereço do objeto host com layout x86_64. O `addend` precisa ser somado (ex.: +0x10 em
 *     `__ZTVN10__cxxabiv117__class_type_infoE`).
 *  5. Weak binds: ignorar (recaem sobre slots já rebaseados para definições locais).
 *  6. Rodar `init_funcs` em ordem via dispatch.
 */
#ifndef SC_FIXUPS_FORMAT_H
#define SC_FIXUPS_FORMAT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
#define SCFX_STATIC_ASSERT(c, m) static_assert(c, m)
extern "C" {
#else
#define SCFX_STATIC_ASSERT(c, m) _Static_assert(c, m)
#endif

#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ != __ORDER_LITTLE_ENDIAN__
#error "fixups.bin é little-endian; host big-endian não suportado"
#endif

#define SCFX_MAGIC "SCFX0001" /* 8 bytes, sem NUL no arquivo */
#define SCFX_VERSION 1u
#define SCFX_HEADER_SIZE 240u
#define SCFX_TABLE_COUNT 9u
#define SCFX_NO_IMPORT 0xFFFFFFFFu

/* Valores copiados de <mach-o/loader.h> */
#define SCFX_REBASE_TYPE_POINTER 1u
#define SCFX_BIND_TYPE_POINTER 1u
#define SCFX_BIND_SYMBOL_FLAGS_WEAK_IMPORT 0x1u
#define SCFX_BIND_SYMBOL_FLAGS_NON_WEAK_DEFINITION 0x8u

#define SCFX_BIND_KIND_NORMAL 0u
#define SCFX_BIND_KIND_LAZY 1u

typedef enum ScfxTableId {
    SCFX_TABLE_SEGMENTS = 0,
    SCFX_TABLE_REBASES = 1,
    SCFX_TABLE_BINDS = 2,
    SCFX_TABLE_LAZY_BINDS = 3,
    SCFX_TABLE_WEAK_BINDS = 4,
    SCFX_TABLE_IMPORTS = 5,
    SCFX_TABLE_INIT_FUNCS = 6,
    SCFX_TABLE_UNALIGNED_FUNCS = 7,
    SCFX_TABLE_STRINGS = 8
} ScfxTableId;

/* Descritor de tabela (16 B). */
typedef struct ScfxTable {
    uint64_t offset;     /*  0: offset no arquivo (múltiplo de 8) */
    uint32_t count;      /*  8: número de entradas (STRINGS: bytes) */
    uint32_t entry_size; /* 12: sizeof da entrada */
} ScfxTable;

/* Cabeçalho (240 B). */
typedef struct ScfxHeader {
    char magic[8];                 /*   0: "SCFX0001" */
    uint32_t version;              /*   8: SCFX_VERSION */
    uint32_t flags;                /*  12: 0 */
    uint32_t header_size;          /*  16: SCFX_HEADER_SIZE */
    uint32_t table_count;          /*  20: SCFX_TABLE_COUNT */
    uint64_t file_size;            /*  24: tamanho total do arquivo */
    uint64_t image_base;           /*  32: vmaddr de __TEXT (0x100000000) */
    uint64_t image_span;           /*  40: fim de __DATA alinhado a 16 KB - image_base */
    uint64_t text_vmaddr;          /*  48: __TEXT,__text */
    uint64_t text_size;            /*  56 */
    uint64_t import_region_offset; /*  64: início da faixa de imports (offset de imagem) */
    uint32_t import_slot_size;     /*  72: 16 */
    uint32_t import_func_count;    /*  76: slots atribuídos a imports de função */
    uint32_t import_dlsym_slots;   /*  80: slots extras para dlsym (D8) */
    uint32_t reserved0;            /*  84: 0 */
    uint64_t import_region_size;   /*  88: (import_func_count + import_dlsym_slots) * import_slot_size */
    ScfxTable tables[SCFX_TABLE_COUNT]; /* 96: índice = ScfxTableId */
} ScfxHeader;

/* Segmento copiável (64 B). */
typedef struct ScfxSegment {
    char name[16];     /*  0: "__TEXT" / "__DATA", preenchido com NUL */
    uint64_t vmaddr;   /* 16: endereço original (absoluto) */
    uint64_t vmsize;   /* 24 */
    uint64_t fileoff;  /* 32: offset no binário SimCitysub */
    uint64_t filesize; /* 40 */
    uint32_t initprot; /* 48: VM_PROT_* original */
    uint32_t maxprot;  /* 52 */
    uint8_t is_text;   /* 56: 1 para __TEXT */
    uint8_t pad[7];    /* 57: 0 */
} ScfxSegment;

/* Rebase (16 B). */
typedef struct ScfxRebase {
    uint64_t offset; /* 0: offset de imagem do ponteiro */
    uint8_t kind;    /* 8: SCFX_REBASE_TYPE_POINTER */
    uint8_t pad[7];  /* 9: 0 */
} ScfxRebase;

/* Bind normal ou lazy (24 B). */
typedef struct ScfxBind {
    uint64_t offset;    /*  0: offset de imagem do slot */
    uint32_t import_id; /*  8: índice em IMPORTS */
    uint8_t kind;       /* 12: SCFX_BIND_KIND_NORMAL / SCFX_BIND_KIND_LAZY */
    uint8_t is_data;    /* 13: cópia de imports[import_id].is_data */
    uint8_t flags;      /* 14: BIND_SYMBOL_FLAGS_* */
    uint8_t bind_type;  /* 15: SCFX_BIND_TYPE_POINTER */
    int64_t addend;     /* 16: somado ao endereço resolvido */
} ScfxBind;

/* Weak bind (32 B) — só registro/auditoria. */
typedef struct ScfxWeakBind {
    uint64_t offset;    /*  0 */
    uint32_t name_off;  /*  8: em STRINGS */
    uint32_t name_len;  /* 12 */
    int64_t addend;     /* 16 */
    uint8_t flags;      /* 24 */
    uint8_t bind_type;  /* 25 */
    uint8_t pad[2];     /* 26: 0 */
    uint32_t import_id; /* 28: SCFX_NO_IMPORT se o símbolo é definição local */
} ScfxWeakBind;

/* Import (24 B). */
typedef struct ScfxImport {
    uint32_t id;           /*  0: == índice na tabela */
    uint8_t is_data;       /*  4: 1 = import de dado */
    uint8_t has_callback;  /*  5: 1 = recebe ponteiro de função (D4) */
    uint8_t pad[2];        /*  6: 0 */
    int64_t synth_offset;  /*  8: offset de imagem do slot (função) ou -1 (dado) */
    uint32_t name_off;     /* 16: em STRINGS */
    uint32_t name_len;     /* 20 */
} ScfxImport;

SCFX_STATIC_ASSERT(sizeof(ScfxTable) == 16, "ScfxTable");
SCFX_STATIC_ASSERT(sizeof(ScfxHeader) == SCFX_HEADER_SIZE, "ScfxHeader");
SCFX_STATIC_ASSERT(offsetof(ScfxHeader, file_size) == 24, "ScfxHeader.file_size");
SCFX_STATIC_ASSERT(offsetof(ScfxHeader, import_region_offset) == 64, "ScfxHeader.import_region_offset");
SCFX_STATIC_ASSERT(offsetof(ScfxHeader, import_region_size) == 88, "ScfxHeader.import_region_size");
SCFX_STATIC_ASSERT(offsetof(ScfxHeader, tables) == 96, "ScfxHeader.tables");
SCFX_STATIC_ASSERT(sizeof(ScfxSegment) == 64, "ScfxSegment");
SCFX_STATIC_ASSERT(offsetof(ScfxSegment, initprot) == 48, "ScfxSegment.initprot");
SCFX_STATIC_ASSERT(offsetof(ScfxSegment, is_text) == 56, "ScfxSegment.is_text");
SCFX_STATIC_ASSERT(sizeof(ScfxRebase) == 16, "ScfxRebase");
SCFX_STATIC_ASSERT(sizeof(ScfxBind) == 24, "ScfxBind");
SCFX_STATIC_ASSERT(offsetof(ScfxBind, kind) == 12, "ScfxBind.kind");
SCFX_STATIC_ASSERT(offsetof(ScfxBind, addend) == 16, "ScfxBind.addend");
SCFX_STATIC_ASSERT(sizeof(ScfxWeakBind) == 32, "ScfxWeakBind");
SCFX_STATIC_ASSERT(offsetof(ScfxWeakBind, flags) == 24, "ScfxWeakBind.flags");
SCFX_STATIC_ASSERT(offsetof(ScfxWeakBind, import_id) == 28, "ScfxWeakBind.import_id");
SCFX_STATIC_ASSERT(sizeof(ScfxImport) == 24, "ScfxImport");
SCFX_STATIC_ASSERT(offsetof(ScfxImport, synth_offset) == 8, "ScfxImport.synth_offset");
SCFX_STATIC_ASSERT(offsetof(ScfxImport, name_off) == 16, "ScfxImport.name_off");

/* Ponteiro para o início de uma tabela (sem validação; validar header antes). */
static inline const void *scfx_table(const ScfxHeader *h, ScfxTableId t) {
    return (const unsigned char *)h + h->tables[t].offset;
}

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* SC_FIXUPS_FORMAT_H */
