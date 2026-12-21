/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

//==================================================================================================
// Macros
//==================================================================================================

/**
 * @brief Performs a static assertion.
 *
 * @param a Expression to assert.
 * @param b Expected value.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT(a, b) ((void)sizeof(char[(((a) == (b)) ? 1 : -1)]))

/**
 * @brief Performs a static assertion on the size of a type.
 *
 * @param a Type to assert.
 * @param b Expected size.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT_SIZE(a, b) STATIC_ASSERT(sizeof(a), b)

/**
 * @brief Performs a static assertion on the alignment of a type.
 *
 * @param a Type to assert.
 * @param b Expected alignment.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT_ALIGNMENT(a, b) STATIC_ASSERT(_Alignof(a), b)

/**
 * @brief Distance between the anchor object of the relocation probe of a library and the address
 * that the probe holds. It must match the one in libs/probe.c.
 */
#define RELOCATION_PROBE_OFFSET 0x90000000u

/**
 * @brief Alignment of the loadable segments of libmul-aligned.so, and of the object that it defines,
 * which is larger than a page. It must match the one in libs/aligned.c.
 */
#define LARGE_ALIGNMENT 0x10000u

/**
 * @brief Names of the tables of dynamic and PLT relocations of a library, which hold RELA
 * relocations on x86-64, and REL relocations on i386.
 */
#if defined(__x86_64__)
#define DYNAMIC_RELOCATIONS ".rela.dyn"
#define PLT_RELOCATIONS ".rela.plt"
#else
#define DYNAMIC_RELOCATIONS ".rel.dyn"
#define PLT_RELOCATIONS ".rel.plt"
#endif

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Opens a dynamic load library.
void *open_library(const char *path)
{
    void *handle = dlopen(path, RTLD_LAZY);
    assert(handle != NULL);
    return (handle);
}

// Closes a dynamic load library.
void close_library(void *handle)
{
    assert(dlclose(handle) == 0);
}

// Resolves a symbol in a dynamic load library.
void *resolve_symbol(void *handle, const char *symbol)
{
    void *sym = dlsym(handle, symbol);
    assert(sym != NULL);
    return (sym);
}

// Tests if dlopen() and dlclose() work.
void test_dlopen_dlclose(const char *path)
{
    void *handle = open_library(path);
    close_library(handle);
}

// Tests if dlsym() works.
void test_dlsym(const char *path)
{
    void *handle = open_library(path);

    int (*add)(int, int) = NULL;
    *(void **)(&add) = resolve_symbol(handle, "add");
    assert(add != NULL);
    assert(add(1, 2) == 3);

    int (*fast_mul)(int, int) = NULL;
    *(void **)(&fast_mul) = resolve_symbol(handle, "fast_mul");
    assert(fast_mul != NULL);
    assert(fast_mul(7, 2) == 14);

    int (*slow_mul)(int, int) = NULL;
    *(void **)(&slow_mul) = resolve_symbol(handle, "slow_mul");
    assert(slow_mul != NULL);
    assert(slow_mul(3, 4) == 12);

    int (*multiply)(int, int) = NULL;
    *(void **)(&multiply) = resolve_symbol(handle, "multiply");
    assert(multiply != NULL);
    assert(multiply(7, 6) == 42);

    const char **version = resolve_symbol(handle, "VERSION");
    assert(version != NULL);
    assert(!strcmp(*version, "0.0.1"));

    const char *(*get_version)(void) = NULL;
    *(void **)(&get_version) = resolve_symbol(handle, "get_version");
    assert(get_version != NULL);
    assert(!strcmp(get_version(), "0.0.1"));

    close_library(handle);
}

// Tests if dladdr() works.
void test_dladdr(const char *path)
{
    void *handle = open_library(path);

    int (*add)(int, int) = NULL;
    *(void **)(&add) = resolve_symbol(handle, "add");
    assert(add != NULL);

    void *add_addr = *(void **)(&add);

    Dl_info_t info;
    assert(dladdr(add_addr, &info) == 0);
    assert(!strcmp(info.dli_fname, path));
    assert(info.dli_fbase != NULL);
    assert(!strcmp(info.dli_sname, "add"));
    assert(info.dli_saddr == add_addr);

    close_library(handle);
}

// Tests if equivalent spellings of a library path share one handle.
void test_dlopen_equivalent_paths(const char *path, const char *equivalent)
{
    void *handle = open_library(path);
    void *same = open_library(equivalent);
    assert(same == handle);
    close_library(same);
    close_library(handle);
}

// Tests if a library path with a trailing separator fails to open.
void test_dlopen_trailing_separator(const char *path)
{
    assert(dlopen(path, RTLD_LAZY) == NULL);
}

// Loads a library, and returns the address at which it was loaded, after unloading it.
static void *load_and_unload(const char *path)
{
    void *handle = open_library(path);

    Dl_info_t info;
    assert(dladdr(resolve_symbol(handle, "add"), &info) == 0);
    assert(info.dli_fbase != NULL);

    close_library(handle);
    return (info.dli_fbase);
}

// Copies a library without the section headers that the loader needs, so that loading the copy
// fails after the segments of the library are mapped.
static void copy_without_section_headers(const char *path, const char *copy)
{
    struct stat st;
    assert(stat(path, &st) == 0);
    const size_t size = (size_t)st.st_size;
    assert(size >= 64);

    unsigned char *bytes = malloc(size);
    assert(bytes != NULL);
    FILE *stream = fopen(path, "rb");
    assert(stream != NULL);
    assert(fread(bytes, 1, size, stream) == size);
    assert(fclose(stream) == 0);

    // Clear the offset of the section header table (e_shoff), which is at offset 40 of the header
    // of a 64-bit file (ELFCLASS64 in e_ident[EI_CLASS]), and at offset 32 of a 32-bit one.
    if (bytes[4] == 2) {
        memset(&bytes[40], 0, 8);
    } else {
        memset(&bytes[32], 0, 4);
    }

    stream = fopen(copy, "wb");
    assert(stream != NULL);
    assert(fwrite(bytes, 1, size, stream) == size);
    assert(fclose(stream) == 0);
    free(bytes);
}

// Tests if dlclose() releases the addresses of a library, so that loading it again reuses them.
// The loader places a library at the same addresses as long as the address space is the same.
void test_dlclose_release(const char *path)
{
    void *base = load_and_unload(path);
    assert(load_and_unload(path) == base);
}

// Tests if a dlopen() that fails after mapping the segments of a library releases its addresses. A
// copy of the library without section headers gets the addresses that the library would get, but
// loading it fails.
void test_dlopen_failure_release(const char *path, const char *broken)
{
    copy_without_section_headers(path, broken);
    void *base = load_and_unload(path);
    assert(dlopen(broken, RTLD_LAZY) == NULL);
    assert(load_and_unload(path) == base);
    assert(unlink(broken) == 0);
}

// Reads a little-endian field of an ELF file.
static uint64_t read_field(const unsigned char *bytes, size_t offset, size_t size)
{
    uint64_t value = 0;
    for (size_t i = 0; i < size; i++) {
        value |= (uint64_t)bytes[offset + i] << (8 * i);
    }
    return (value);
}

// Writes a little-endian field of an ELF file.
static void write_field(unsigned char *bytes, size_t offset, size_t size, uint64_t value)
{
    for (size_t i = 0; i < size; i++) {
        bytes[offset + i] = (unsigned char)(value >> (8 * i));
    }
}

// Reads an ELF file, and returns its bytes, which the caller frees, and stores their number in
// `size`.
static unsigned char *read_file(const char *path, size_t *size)
{
    struct stat st;
    assert(stat(path, &st) == 0);
    *size = (size_t)st.st_size;
    assert(*size >= 64);

    unsigned char *bytes = malloc(*size);
    assert(bytes != NULL);
    FILE *stream = fopen(path, "rb");
    assert(stream != NULL);
    assert(fread(bytes, 1, *size, stream) == *size);
    assert(fclose(stream) == 0);
    return (bytes);
}

// Returns the number of bytes that the loadable segments of a library span, from the lowest page of
// the lowest one to the end of the highest page of the highest one, as the program headers of its
// file describe them, and stores the address of that lowest page, the link base of the library, in
// `link_base`, and the end of the highest page of the lowest segment in `low_end`.
static size_t load_span(const char *path, uint64_t *link_base, uint64_t *low_end)
{
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);

    // Locate the program header table (e_phoff, e_phentsize, and e_phnum) in the header of a 64-bit
    // file (ELFCLASS64 in e_ident[EI_CLASS]), or of a 32-bit one. Each entry must hold the fields
    // that are read below, and the table must lie within the file. The checks are done in 64 bits,
    // so that they cannot overflow.
    const int is_64bit = (bytes[4] == 2);
    const uint64_t phoff = read_field(bytes, is_64bit ? 32 : 28, is_64bit ? 8 : 4);
    const uint64_t phentsize = read_field(bytes, is_64bit ? 54 : 42, 2);
    const uint64_t phnum = read_field(bytes, is_64bit ? 56 : 44, 2);
    assert(phentsize >= (is_64bit ? 56 : 32));
    assert((phoff <= size) && (phnum * phentsize <= size - phoff));

    // Span the loadable segments (PT_LOAD) that occupy memory (p_vaddr and p_memsz).
    const uint64_t page_size = (uint64_t)sysconf(_SC_PAGESIZE);
    uint64_t low = UINT64_MAX;
    uint64_t high = 0;
    for (uint64_t i = 0; i < phnum; i++) {
        const unsigned char *phdr = &bytes[(size_t)(phoff + i * phentsize)];
        const uint64_t type = read_field(phdr, 0, 4);
        const uint64_t vaddr = read_field(phdr, is_64bit ? 16 : 8, is_64bit ? 8 : 4);
        const uint64_t memsz = read_field(phdr, is_64bit ? 40 : 20, is_64bit ? 8 : 4);
        if ((type != 1) || (memsz == 0)) {
            continue;
        }
        const uint64_t first_page = vaddr / page_size * page_size;
        const uint64_t end = (vaddr + memsz + page_size - 1) / page_size * page_size;
        if (first_page < low) {
            low = first_page;
            *low_end = end;
        }
        high = (end > high) ? end : high;
    }
    free(bytes);

    assert(low < high);
    *link_base = low;
    return ((size_t)(high - low));
}

// Tests if a library lies in the range that the loader reserves for it, which starts at the base
// address that dladdr() reports and spans the loadable segments of the library, and if dlclose()
// releases that whole range. The lowest loadable segment of the library must be linked at
// `expected_link_base`, so that the test does not pass on a library linked elsewhere.
void test_load_range(const char *path, uint64_t expected_link_base)
{
    uint64_t link_base = 0;
    uint64_t low_end = 0;
    const size_t span = load_span(path, &link_base, &low_end);
    assert(link_base == expected_link_base);
    void *handle = open_library(path);

    Dl_info_t info;
    assert(dladdr(resolve_symbol(handle, "add"), &info) == 0);
    const uintptr_t base = (uintptr_t)info.dli_fbase;

    // Every symbol of the library lies in the range. The symbols are distinct objects, so their
    // addresses are compared as integers.
    const char *symbols[] = {"add", "fast_mul", "slow_mul", "multiply", "get_version", "VERSION"};
    for (size_t i = 0; i < sizeof(symbols) / sizeof(symbols[0]); i++) {
        const uintptr_t symbol = (uintptr_t)resolve_symbol(handle, symbols[i]);
        assert((symbol >= base) && (symbol - base < span));
    }

    // The lowest page of the range holds the ELF header of the library.
    assert(memcmp(info.dli_fbase, "\177ELF", 4) == 0);

    close_library(handle);

    // No page of the range is reserved or mapped anymore: a mapping of the same size gets it.
    void *mapping = mmap(NULL, span, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert((uintptr_t)mapping == base);
    memset(mapping, 0xab, span);
    assert(munmap(mapping, span) == 0);
}

// Types of the program headers of loadable segments (PT_LOAD), and of the one that tells the
// permissions of the stack (PT_GNU_STACK).
#define PROGRAM_HEADER_LOAD 1
#define PROGRAM_HEADER_GNU_STACK 0x6474e551

// Returns the offset in an ELF file of its first program header of type `type`, which must exist.
static size_t find_program_header(const unsigned char *bytes, size_t size, uint64_t type)
{
    const int is_64bit = (bytes[4] == 2);
    const uint64_t phoff = read_field(bytes, is_64bit ? 32 : 28, is_64bit ? 8 : 4);
    const uint64_t phentsize = read_field(bytes, is_64bit ? 54 : 42, 2);
    const uint64_t phnum = read_field(bytes, is_64bit ? 56 : 44, 2);
    assert(phentsize >= (is_64bit ? 56 : 32));
    assert((phoff <= size) && (phnum * phentsize <= size - phoff));
    for (uint64_t i = 0; i < phnum; i++) {
        const size_t header = (size_t)(phoff + i * phentsize);
        if (read_field(bytes, header, 4) == type) {
            return (header);
        }
    }
    assert(0);
    return (0);
}

// Tests if dlopen() loads a copy of a library whose program header table also describes an empty
// loadable segment at address 0, below the lowest segment that occupies memory, as it loads the
// library itself: the loader must skip the empty segment when it computes the link base of the
// library, as it does when it maps the segments, or the base of the range that dladdr() reports
// would be an unmapped page. The copy turns the PT_GNU_STACK entry of the library, which describes
// no memory, into a PT_LOAD one.
void test_empty_load_segment(const char *path)
{
    const char *copy = "./libmul-high-empty.so";
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);
    const int is_64bit = (bytes[4] == 2);
    const size_t header = find_program_header(bytes, size, PROGRAM_HEADER_GNU_STACK);
    assert(read_field(bytes, header + (is_64bit ? 16 : 8), is_64bit ? 8 : 4) == 0);
    assert(read_field(bytes, header + (is_64bit ? 40 : 20), is_64bit ? 8 : 4) == 0);
    write_field(bytes, header, 4, PROGRAM_HEADER_LOAD);

    FILE *stream = fopen(copy, "wb");
    assert(stream != NULL);
    assert(fwrite(bytes, 1, size, stream) == size);
    assert(fclose(stream) == 0);
    free(bytes);

    test_load_range(copy, 0x10000000);
    assert(unlink(copy) == 0);
}

// Tests if dlopen() fails to load a library that is linked above every address at which it could
// load the library, and releases the addresses that it reserved for it. The diagnostic shows that
// the load failed on the load bias, which the loader computes once it reserved the addresses.
void test_dlopen_link_base_too_high(const char *path, const char *reference)
{
    void *base = load_and_unload(reference);
    assert(dlopen(path, RTLD_LAZY) == NULL);
    const char *error = dlerror();
    assert((error != NULL) && (strcmp(error, "library is linked above its load address") == 0));
    assert(load_and_unload(reference) == base);
}

// Tests if the loader adds the addend of a relative relocation to the load bias of a library with
// wrapping arithmetic, for an addend with the sign bit set. The relocation probe of the library
// (libs/probe.c) holds the address of an anchor object minus RELOCATION_PROBE_OFFSET, and the
// library is linked at 0x10000000, so the addend, the link-time value of the probe, is just above
// 2 GiB on i386, and about -2 GiB on x86-64. The anchor must lie below RELOCATION_PROBE_OFFSET:
// otherwise the relocated value wraps around, and a loader that adds the addend as a signed value
// with checked arithmetic passes too.
void test_relative_relocation_sign_bit(const char *path)
{
    void *handle = open_library(path);

    const uintptr_t *probe = resolve_symbol(handle, "relocation_probe");
    char *(*anchor)(void) = (char *(*)(void))resolve_symbol(handle, "relocation_probe_anchor");
    const uintptr_t address = (uintptr_t)anchor();
    assert(address < RELOCATION_PROBE_OFFSET);
    assert(*probe == address - RELOCATION_PROBE_OFFSET);

    close_library(handle);
}

// Returns the offset in an ELF file of the header of a section of the file, which must exist.
static size_t find_section(const unsigned char *bytes, size_t size, const char *name)
{
    // Locate the section header table (e_shoff, e_shentsize, e_shnum, and e_shstrndx), and the
    // section that holds the names of sections (sh_offset of section e_shstrndx), as load_span()
    // locates the program header table.
    const int is_64bit = (bytes[4] == 2);
    const uint64_t shoff = read_field(bytes, is_64bit ? 40 : 32, is_64bit ? 8 : 4);
    const uint64_t shentsize = read_field(bytes, is_64bit ? 58 : 46, 2);
    const uint64_t shnum = read_field(bytes, is_64bit ? 60 : 48, 2);
    const uint64_t shstrndx = read_field(bytes, is_64bit ? 62 : 50, 2);
    assert(shentsize >= (is_64bit ? 64 : 40));
    assert((shoff <= size) && (shnum * shentsize <= size - shoff) && (shstrndx < shnum));
    const size_t names_header = (size_t)(shoff + shstrndx * shentsize);
    const uint64_t names = read_field(bytes, names_header + (is_64bit ? 24 : 16), is_64bit ? 8 : 4);
    const uint64_t names_size =
        read_field(bytes, names_header + (is_64bit ? 32 : 20), is_64bit ? 8 : 4);
    assert((names <= size) && (names_size <= size - names));

    // Compare the name of each section (sh_name), which must be a string of the table of names.
    for (uint64_t i = 0; i < shnum; i++) {
        const size_t header = (size_t)(shoff + i * shentsize);
        const uint64_t name_offset = read_field(bytes, header, 4);
        assert(name_offset < names_size);
        const char *section_name = (const char *)&bytes[names + name_offset];
        assert(memchr(section_name, '\0', (size_t)(names_size - name_offset)) != NULL);
        if (strcmp(section_name, name) == 0) {
            return (header);
        }
    }
    assert(!"section not found");
    return (0);
}

// Fields of a section of a library: its address (sh_addr), the target (r_offset) of its first
// entry, a relocation, and the name (st_name), section index (st_shndx) and value (st_value) of its
// last entry, a symbol.
enum section_field { SH_ADDR, R_OFFSET, ST_NAME, ST_SHNDX, ST_VALUE };

// Section index of the absolute symbols (SHN_ABS).
#define SECTION_INDEX_ABSOLUTE 0xfff1

// Returns the offset in the file of a library of a field of a section of the library. The entries
// of the section span sh_size bytes from sh_offset, sh_entsize bytes each: an Elf32_Rel or
// Elf64_Rela record for a relocation (the guest ABIs use REL on i386 and RELA on x86-64), and an
// Elf32_Sym or Elf64_Sym record for a symbol. The section must hold a complete one: the first one,
// a relocation, whose target (r_offset) starts it, or the last one, a symbol. The name of a symbol
// starts it, and its value lies as far from its start as an address is wide; its section index
// lies at byte 14 of an Elf32_Sym and 6 of an Elf64_Sym.
static size_t find_field(const char *path, const char *section, enum section_field field)
{
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);
    const int is_64bit = (bytes[4] == 2);
    const size_t width = is_64bit ? 8 : 4;
    const size_t header = find_section(bytes, size, section);
    size_t offset = header + (is_64bit ? 16 : 12);
    if (field != SH_ADDR) {
        const uint64_t record_size =
            (field == R_OFFSET) ? (is_64bit ? 24 : 8) : (is_64bit ? 24 : 16);
        const uint64_t section_size = read_field(bytes, header + (is_64bit ? 32 : 20), width);
        const uint64_t entry_size = read_field(bytes, header + (is_64bit ? 56 : 36), width);
        offset = (size_t)read_field(bytes, header + (is_64bit ? 24 : 16), width);
        assert((entry_size == record_size) && (section_size >= entry_size));
        assert((offset <= size) && (section_size <= size - offset));
        if (field != R_OFFSET) {
            assert(section_size % entry_size == 0);
            offset += (size_t)(section_size - entry_size);
            if (field == ST_SHNDX) {
                offset += is_64bit ? 6 : 14;
            } else if (field == ST_VALUE) {
                offset += width;
            }
        }
    }
    free(bytes);
    return (offset);
}

// Returns the name of the last symbol of a library, which the caller frees.
static char *last_symbol_name(const char *path)
{
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);
    const int is_64bit = (bytes[4] == 2);
    const size_t width = is_64bit ? 8 : 4;
    const size_t strings = find_section(bytes, size, ".dynstr");
    const uint64_t start = read_field(bytes, strings + (is_64bit ? 24 : 16), width);
    const uint64_t length = read_field(bytes, strings + (is_64bit ? 32 : 20), width);
    const uint64_t name = read_field(bytes, find_field(path, ".dynsym", ST_NAME), 4);
    assert((start <= size) && (length <= size - start) && (name < length));
    assert(memchr(&bytes[start + name], '\0', (size_t)(length - name)) != NULL);
    char *result = strdup((const char *)&bytes[start + name]);
    assert(result != NULL);
    free(bytes);
    return (result);
}

// Tests if dlopen() fails to load a copy of a library whose file holds `value` in its `width` bytes
// at `offset`, with the error `expected`, and releases the addresses that it reserved for the copy.
// The copy is loaded with RTLD_GLOBAL, so that the loader would also publish its symbols.
void test_dlopen_bad_value(const char *path, size_t offset, size_t width, uint64_t value,
                           const char *expected)
{
    const char *copy = "./libmul-high-broken.so";
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);
    assert(offset <= size - width);
    write_field(bytes, offset, width, value);

    FILE *stream = fopen(copy, "wb");
    assert(stream != NULL);
    assert(fwrite(bytes, 1, size, stream) == size);
    assert(fclose(stream) == 0);
    free(bytes);

    void *base = load_and_unload(path);
    assert(dlopen(copy, RTLD_LAZY | RTLD_GLOBAL) == NULL);
    const char *error = dlerror();
    assert((error != NULL) && (strcmp(error, expected) == 0));
    assert(load_and_unload(path) == base);
    assert(unlink(copy) == 0);
}

// Tests if dlopen() fails to load a copy of a library that holds `address` in a field of a section,
// with the error `expected`, as test_dlopen_bad_value() does.
void test_dlopen_bad_address(const char *path, const char *section, enum section_field field,
                             uint64_t address, const char *expected)
{
    test_dlopen_bad_value(path, find_field(path, section, field), sizeof(uintptr_t), address,
                          expected);
}

// Tests if dlopen() fails to load a copy of a library whose lowest loadable segment declares an
// alignment (p_align) that is not a power of two, or a power of two that does not divide the
// difference between the address (p_vaddr) and the offset (p_offset) of the segment, as
// test_dlopen_bad_value() does. The segment must lie at an address other than its offset.
void test_dlopen_bad_alignment(const char *path)
{
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);
    const int is_64bit = (bytes[4] == 2);
    const size_t width = is_64bit ? 8 : 4;
    const size_t header = find_program_header(bytes, size, PROGRAM_HEADER_LOAD);
    const uint64_t offset = read_field(bytes, header + (is_64bit ? 8 : 4), width);
    const uint64_t address = read_field(bytes, header + (is_64bit ? 16 : 8), width);
    const size_t alignment = header + (is_64bit ? 48 : 28);
    free(bytes);

    // Twice the largest power of two that divides the difference.
    const uint64_t difference = address - offset;
    assert(difference != 0);
    const uint64_t misaligned = (difference & (~difference + 1)) << 1;
    assert(is_64bit || (misaligned <= UINT32_MAX));

    test_dlopen_bad_value(path, alignment, width, 3, "PT_LOAD alignment is not a power of two");
    test_dlopen_bad_value(path, alignment, width, misaligned,
                          "PT_LOAD address is not congruent to its offset");
}

// Tests if dlopen() honors an alignment of the loadable segments of a library that is larger than a
// page: the library must load at an address congruent to its link base modulo that alignment, so
// that the object that the library aligns to it at link time stays aligned. Before each load, the
// test maps from none to all but one of the pages of that alignment, which moves the range that the
// loader reserves for the library: a loader that aligns the library to a page only places it at an
// unaligned address in most of these loads.
void test_dlopen_large_alignment(const char *path)
{
    uint64_t link_base = 0;
    uint64_t low_end = 0;
    load_span(path, &link_base, &low_end);

    const size_t page_size = (size_t)sysconf(_SC_PAGESIZE);
    for (size_t pages = 0; pages < LARGE_ALIGNMENT / page_size; pages++) {
        const size_t length = pages * page_size;
        void *shift = NULL;
        if (length != 0) {
            shift = mmap(NULL, length, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            assert(shift != MAP_FAILED);
        }

        void *handle = open_library(path);
        void *object = resolve_symbol(handle, "aligned_object");
        assert((uintptr_t)object % LARGE_ALIGNMENT == 0);
        Dl_info_t info;
        assert(dladdr(object, &info) == 0);
        assert(((uintptr_t)info.dli_fbase - (uintptr_t)link_base) % LARGE_ALIGNMENT == 0);
        close_library(handle);

        if (shift != NULL) {
            assert(munmap(shift, length) == 0);
        }
    }
}

// Tests if dlopen() loads a copy of a library whose last symbol is absolute (SHN_ABS) and holds the
// highest address, and if dlsym() resolves that symbol to its value: no load bias applies to an
// absolute symbol, so its address does not overflow.
void test_dlopen_absolute_symbol(const char *path)
{
    const char *copy = "./libmul-high-absolute.so";
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);
    write_field(bytes, find_field(path, ".dynsym", ST_SHNDX), 2, SECTION_INDEX_ABSOLUTE);
    write_field(bytes, find_field(path, ".dynsym", ST_VALUE), sizeof(uintptr_t), UINTPTR_MAX);

    FILE *stream = fopen(copy, "wb");
    assert(stream != NULL);
    assert(fwrite(bytes, 1, size, stream) == size);
    assert(fclose(stream) == 0);
    free(bytes);

    char *name = last_symbol_name(path);
    void *handle = dlopen(copy, RTLD_LAZY);
    assert(handle != NULL);
    assert((uintptr_t)dlsym(handle, name) == UINTPTR_MAX);
    assert(dlclose(handle) == 0);
    free(name);
    assert(unlink(copy) == 0);
}

// Tests if dladdr() returns only names that end with a NUL within the string table of a library
// (.dynstr). A copy of the library whose string table ends one byte earlier, before the NUL of its
// last name, loads, but that name does not end within the table: dladdr() must not return it for
// the address of the symbol that it names, which the library must define.
void test_dladdr_unterminated_name(const char *path)
{
    const char *copy = "./libmul-high-unterminated.so";
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);
    const int is_64bit = (bytes[4] == 2);
    const size_t width = is_64bit ? 8 : 4;

    // Locate the string table (sh_addr, sh_offset, and sh_size), which starts and ends with a NUL,
    // and its last name, which starts after the NUL that precedes the last one.
    const size_t strings = find_section(bytes, size, ".dynstr");
    const uint64_t strings_address = read_field(bytes, strings + (is_64bit ? 16 : 12), width);
    const uint64_t start = read_field(bytes, strings + (is_64bit ? 24 : 16), width);
    const uint64_t length = read_field(bytes, strings + (is_64bit ? 32 : 20), width);
    assert((start <= size) && (length <= size - start) && (length >= 2));
    assert((bytes[start] == '\0') && (bytes[start + length - 1] == '\0'));
    uint64_t last_name = length - 1;
    while (bytes[start + last_name - 1] != '\0') {
        last_name--;
    }
    assert(last_name < length - 1);

    // Get the value (st_value) of a symbol that the last name names (st_name), and that a section
    // of the library defines (st_shndx). The symbols span sh_size bytes from sh_offset, and their
    // fields lie as find_field() describes.
    const size_t symbols = find_section(bytes, size, ".dynsym");
    const uint64_t first = read_field(bytes, symbols + (is_64bit ? 24 : 16), width);
    const uint64_t symbols_size = read_field(bytes, symbols + (is_64bit ? 32 : 20), width);
    const uint64_t symbol_size = is_64bit ? 24 : 16;
    assert((first <= size) && (symbols_size <= size - first));
    int found = 0;
    uint64_t value = 0;
    for (uint64_t offset = first; offset + symbol_size <= first + symbols_size;
         offset += symbol_size) {
        const uint64_t shndx = read_field(bytes, (size_t)offset + (is_64bit ? 6 : 14), 2);
        if ((read_field(bytes, (size_t)offset, 4) == last_name) && (shndx != 0) &&
            (shndx != SECTION_INDEX_ABSOLUTE)) {
            value = read_field(bytes, (size_t)offset + width, width);
            found = 1;
        }
    }
    assert(found);

    // Write the copy, whose string table ends before the NUL of its last name.
    write_field(bytes, strings + (is_64bit ? 32 : 20), width, length - 1);
    FILE *stream = fopen(copy, "wb");
    assert(stream != NULL);
    assert(fwrite(bytes, 1, size, stream) == size);
    assert(fclose(stream) == 0);
    free(bytes);

    // The string table of the copy and the symbol lie as far from the base address that dladdr()
    // reports as from the link base of the library. They are distinct objects, so their addresses
    // are compared as integers.
    uint64_t link_base = 0;
    uint64_t low_end = 0;
    load_span(path, &link_base, &low_end);
    void *handle = open_library(copy);
    Dl_info_t info;
    assert(dladdr(resolve_symbol(handle, "add"), &info) == 0);
    const uintptr_t base = (uintptr_t)info.dli_fbase;
    const uintptr_t table = base + (uintptr_t)(strings_address - link_base);
    const uintptr_t table_end = table + (uintptr_t)(length - 1);
    void *symbol = (void *)(base + (uintptr_t)(value - link_base));

    // dladdr() returns the name of another symbol, which ends with a NUL within the table.
    assert(dladdr(symbol, &info) == 0);
    const uintptr_t symbol_name = (uintptr_t)info.dli_sname;
    assert((symbol_name >= table) && (symbol_name < table_end));
    assert(memchr(info.dli_sname, '\0', (size_t)(table_end - symbol_name)) != NULL);

    close_library(handle);
    assert(unlink(copy) == 0);
}

// Returns the lowest file descriptor that is not open, which is the one that the next open() gets.
static int lowest_free_descriptor(void)
{
    const int fd = dup(STDIN_FILENO);
    assert(fd >= 0);
    assert(close(fd) == 0);
    return (fd);
}

// Tests if the loader keeps no descriptor of the file of a library: dlopen() closes the file once
// it has read it, whether it loads the library or not, so that a loaded library does not count
// against the descriptor limit of the process.
void test_dlopen_closes_file(const char *path, const char *unloadable)
{
    const int fd = lowest_free_descriptor();

    void *handle = open_library(path);
    assert(lowest_free_descriptor() == fd);
    close_library(handle);
    assert(lowest_free_descriptor() == fd);

    // The loader reads this library before it fails to load it.
    assert(dlopen(unloadable, RTLD_LAZY) == NULL);
    assert(lowest_free_descriptor() == fd);
}

// Tests if dlopen() with RTLD_GLOBAL publishes the symbols of a library at the addresses that its
// handle resolves: the global scope must add the load bias of the library to the value of each
// symbol, as lookups through the handle do, and not its load address. RTLD_GLOBAL keeps the library
// loaded until the program exits, so this test runs after every test that unloads libraries.
void test_global_symbol_address(const char *path, const char *symbol)
{
    void *handle = dlopen(path, RTLD_LAZY | RTLD_GLOBAL);
    assert(handle != NULL);

    void *local = resolve_symbol(handle, symbol);
    void *global = dlsym(RTLD_DEFAULT, symbol);
    assert((global != NULL) && (global == local));

    close_library(handle);
}

/**
 * @brief Tests system calls to operate on dynamic load libraries.
 *
 * @param argc Number of command-line arguments (unused).
 * @param argv List of command-line arguments (unused).
 *
 * @returns Always returns zero. If a test fails, the program will abort.
 */
int main(int argc, const char *argv[])
{
    (void)argc;
    (void)argv;

    // Assert types in <dlfcn.h>.
    STATIC_ASSERT_SIZE(Dl_info_t,
                       sizeof(char *)             // dli_fname
                           + sizeof(void *)       // dli_fbase
                           + sizeof(const char *) // dli_sname
                           + sizeof(void *)       // dli_saddr
    );

    test_dlopen_dlclose("lib/libmul.so");
    test_dlsym("lib/libmul.so");
    test_dladdr("lib/libmul.so");
    test_dlopen_equivalent_paths("lib/libmul.so", "./lib//./libmul.so");
    test_dlopen_trailing_separator("lib/libmul.so/");
    test_dlclose_release("lib/libmul.so");
    test_dlopen_failure_release("lib/libmul.so", "./libmul-broken.so");
    test_load_range("lib/libmul.so", 0);

    // A library whose lowest loadable segment is linked at a nonzero address.
    test_dlopen_dlclose("lib/libmul-high.so");
    test_dlsym("lib/libmul-high.so");
    test_dladdr("lib/libmul-high.so");
    test_load_range("lib/libmul-high.so", 0x10000000);
    test_empty_load_segment("lib/libmul-high.so");
    test_relative_relocation_sign_bit("lib/libmul-high.so");
    test_dlopen_link_base_too_high("lib/libmul-too-high.so", "lib/libmul.so");

    // Copies of that library that hold a bad value: an address outside of its image, which spans
    // `span` bytes from 0x10000000, below the image, across its end, or across the end of its
    // lowest segment, at `low_end`, where the next segment starts; a misaligned address; the
    // address of the relocation itself, in the first entry of its table, which the lowest segment
    // maps from the start of the file; a symbol whose address overflows with the bias; another
    // byte order (ELFDATA2MSB in e_ident[EI_DATA]) or machine (EM_ARM in e_machine); or a bad
    // alignment of its lowest segment, which lies at 0x10000000 and starts the file. Last, a copy
    // whose last symbol is absolute and holds the highest address, which loads.
    {
        const char *path = "lib/libmul-high.so";
        const char *section_error = "section lies outside the library image";
        const char *target_error = "relocation target lies outside the library image";
        const char *table_error = "relocation target overlaps a table of the library";
        uint64_t base = 0;
        uint64_t low_end = 0;
        const uint64_t span = load_span(path, &base, &low_end);
        const uint64_t relocation = base + find_field(path, DYNAMIC_RELOCATIONS, R_OFFSET);
        test_dlopen_bad_address(path, ".dynsym", SH_ADDR, base - 0x1000, section_error);
        test_dlopen_bad_address(path, ".dynstr", SH_ADDR, base + span - 8, section_error);
        test_dlopen_bad_address(path, ".dynstr", SH_ADDR, low_end - 8, section_error);
        test_dlopen_bad_address(path, ".hash", SH_ADDR, base - 0x1000, section_error);
        test_dlopen_bad_address(path, DYNAMIC_RELOCATIONS, SH_ADDR, base - 0x1000, section_error);
        test_dlopen_bad_address(path, PLT_RELOCATIONS, SH_ADDR, base - 0x1000, section_error);
        test_dlopen_bad_address(path, ".dynsym", SH_ADDR, base + 1, "misaligned section");
        test_dlopen_bad_address(path, DYNAMIC_RELOCATIONS, R_OFFSET, base - 4, target_error);
        test_dlopen_bad_address(path, DYNAMIC_RELOCATIONS, R_OFFSET, base + span - 2, target_error);
        test_dlopen_bad_address(path, DYNAMIC_RELOCATIONS, R_OFFSET, relocation, table_error);
        test_dlopen_bad_address(path, ".dynsym", ST_VALUE, UINT64_MAX, "symbol address overflows");
        test_dlopen_bad_value(path, 5, 1, 2, "wrong ELF byte order");
        test_dlopen_bad_value(path, 18, 2, 40, "wrong ELF machine");
        test_dlopen_bad_alignment(path);
        test_dlopen_absolute_symbol(path);
    }

    // A copy of libmul-high.so with a GNU hash table only (.gnu.hash), which the loader prefers to
    // a SysV one: the same check of the bounds of its hash table, which lies 4 KiB below its image.
    {
        const char *path = "lib/libmul-high-gnu.so";
        uint64_t base = 0;
        uint64_t low_end = 0;
        load_span(path, &base, &low_end);
        assert(base == 0x10000000);
        test_dlopen_bad_address(path, ".gnu.hash", SH_ADDR, base - 0x1000,
                                "section lies outside the library image");
    }

    // A copy of libmul-high.so whose string table does not end with a NUL.
    test_dladdr_unterminated_name("lib/libmul-high.so");

    // A copy of libmul whose loadable segments are aligned to more than a page. The loader must
    // release the addresses that it reserves to align the library too.
    test_dlopen_large_alignment("lib/libmul-aligned.so");
    test_dlclose_release("lib/libmul-aligned.so");

    // The loader keeps no descriptor of a library, named by a path or by a bare name, which the
    // loader resolves by probing files.
    test_dlopen_closes_file("lib/libmul.so", "lib/libmul-too-high.so");
    test_dlopen_closes_file("libmul.so", "libmul-too-high.so");

    // Last, because RTLD_GLOBAL keeps the library loaded.
    test_global_symbol_address("lib/libmul-high.so", "relocation_probe");

    // Write magic string to signal that the test passed.
    {
        const char *magic_string = "ok";
        write(STDOUT_FILENO, magic_string, 2);
    }

    return (0);
}
