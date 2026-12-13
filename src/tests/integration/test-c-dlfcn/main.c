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
// `link_base`.
static size_t load_span(const char *path, uint64_t *link_base)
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
        low = (first_page < low) ? first_page : low;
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
    const size_t span = load_span(path, &link_base);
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

// Tests if dlopen() fails to load a copy of a library that holds an address outside of the image of
// the library, or a misaligned one, with the error `expected`, and releases the addresses that it
// reserved for the copy. The copy places the section `section` at `address` (sh_addr), or, if
// `relocation` is set, places the target of the first relocation of that section (r_offset, at the
// start of the section, which sh_offset locates) at `address`.
void test_dlopen_bad_address(const char *path, const char *copy, const char *section,
                             int relocation, uint64_t address, const char *expected)
{
    size_t size = 0;
    unsigned char *bytes = read_file(path, &size);
    const int is_64bit = (bytes[4] == 2);
    const size_t width = is_64bit ? 8 : 4;
    const size_t header = find_section(bytes, size, section);
    size_t field = header + (is_64bit ? 16 : 12);
    if (relocation) {
        // The section holds a complete first entry, an Elf32_Rel or Elf64_Rela record (the guest
        // ABIs use REL on i386 and RELA on x86-64), which its r_offset starts.
        const uint64_t section_size = read_field(bytes, header + (is_64bit ? 32 : 20), width);
        const uint64_t entry_size = read_field(bytes, header + (is_64bit ? 56 : 36), width);
        field = (size_t)read_field(bytes, header + (is_64bit ? 24 : 16), width);
        assert((entry_size == (is_64bit ? 24 : 8)) && (section_size >= entry_size));
        assert((field <= size) && (entry_size <= size - field));
    }
    write_field(bytes, field, width, address);

    FILE *stream = fopen(copy, "wb");
    assert(stream != NULL);
    assert(fwrite(bytes, 1, size, stream) == size);
    assert(fclose(stream) == 0);
    free(bytes);

    void *base = load_and_unload(path);
    assert(dlopen(copy, RTLD_LAZY) == NULL);
    const char *error = dlerror();
    assert((error != NULL) && (strcmp(error, expected) == 0));
    assert(load_and_unload(path) == base);
    assert(unlink(copy) == 0);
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
    test_relative_relocation_sign_bit("lib/libmul-high.so");
    test_dlopen_link_base_too_high("lib/libmul-too-high.so", "lib/libmul.so");

    // Copies of that library that hold an address outside of its image, which spans `span` bytes
    // from 0x10000000, or a misaligned one: below the image, or across its end.
    {
        const char *path = "lib/libmul-high.so";
        const char *copy = "./libmul-high-broken.so";
        const char *section_error = "section lies outside the library image";
        const char *target_error = "relocation target lies outside the library image";
        uint64_t base = 0;
        const uint64_t span = load_span(path, &base);
        test_dlopen_bad_address(path, copy, ".dynsym", 0, base - 0x1000, section_error);
        test_dlopen_bad_address(path, copy, ".dynstr", 0, base + span - 8, section_error);
        test_dlopen_bad_address(path, copy, ".hash", 0, base - 0x1000, section_error);
        test_dlopen_bad_address(path, copy, DYNAMIC_RELOCATIONS, 0, base - 0x1000, section_error);
        test_dlopen_bad_address(path, copy, PLT_RELOCATIONS, 0, base - 0x1000, section_error);
        test_dlopen_bad_address(path, copy, ".dynsym", 0, base + 1, "misaligned section");
        test_dlopen_bad_address(path, copy, DYNAMIC_RELOCATIONS, 1, base - 4, target_error);
        test_dlopen_bad_address(path, copy, DYNAMIC_RELOCATIONS, 1, base + span - 2, target_error);
    }

    // Last, because RTLD_GLOBAL keeps the library loaded.
    test_global_symbol_address("lib/libmul-high.so", "relocation_probe");

    // Write magic string to signal that the test passed.
    {
        const char *magic_string = "ok";
        write(STDOUT_FILENO, magic_string, 2);
    }

    return (0);
}
