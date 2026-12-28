#!/usr/bin/env python3
"""Unit tests of ci/check-tizen-so.py: the parsers and every rule of `verify`, over canned header/C#/binutils text.

The real `verify` reads a linked libplx.so with readelf/nm and needs Linux; these tests need neither: `verify_object` takes the tools' output
as text, so each rule is proven RED here (a bad input names the rule) and the clean input GREEN, on any host that runs `make check`.
"""
import importlib.util
import re
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("check_tizen_so", HERE / "check-tizen-so.py")
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)

HEADER = """
#ifndef PLX_HOST_H
#define PLX_HOST_H
/* plx_host_unrelated(...) in a comment is not a declaration */
#define PLX_HOST_ABI_VERSION 1
#define PLX_HOST_OK 0
#define PLX_HOST_E_ARGS (-1)
#define PLX_HOST_EVENT_PAUSE 1  /* OnPause */
#define PLX_HOST_EVENT_RESUME 2
#define PLX_HOST_EVENT_PLAYER_ERROR 24
#define PLX_HOST_PLAYER_VERB_CLOSE 4
typedef void (*PlxHostTask)(void *arg);
typedef void (*PlxOnStopped)(int32_t code, int32_t clean);
typedef int32_t (*PlxRunOnHost)(PlxHostTask task, void *arg);
typedef int32_t (*PlxPlayerOpen)(uint32_t epoch, const char *uri, int32_t x, int32_t y, int32_t w, int32_t h);
typedef int32_t (*PlxPlayerVerb)(uint32_t epoch, uint32_t verb, int64_t arg0, int64_t arg1);
typedef struct PlxHostApi {
    uint32_t size;
    uint32_t abi_version;
    uint32_t flags;
    uint32_t reserved;
    PlxOnStopped on_stopped;
    PlxRunOnHost run_on_host;
    PlxPlayerOpen player_open;
    PlxPlayerVerb player_verb;
} PlxHostApi;
typedef struct PlxHostEvent {
    uint32_t size;
    uint32_t kind;
    uint32_t epoch;
    uint32_t reserved;
    int64_t a;
    int64_t b;
} PlxHostEvent;
#define PLX_HOST_API_V1_SIZE ((uint32_t)(offsetof(PlxHostApi, run_on_host) + sizeof(PlxRunOnHost)))
int32_t plx_host_start(const PlxHostApi *api, const char *launch_json);
int32_t plx_host_post(const PlxHostEvent *event);
void plx_host_stop(void);
#endif
"""

CSHARP = """
static class Native
{
    const string Lib = "libplx.so";
    const string Dl = "libdl.so.2";
    // [DllImport(Lib)] static extern void plx_host_commented(int a);
    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int plx_host_start(ref PlxHostApi api, [MarshalAs(UnmanagedType.LPUTF8Str)] string launchJson);
    [DllImport(Lib)]
    public static extern int plx_host_post(ref PlxHostEvent ev);
    [DllImport(Lib)]
    [SuppressGCTransition]
    public static extern void plx_host_stop();
    [DllImport(Dl)]
    public static extern IntPtr dlopen(string path, int flags);
    public const int PLX_HOST_ABI_VERSION = 1;
    public const int PLX_HOST_E_ARGS = -1;
    public const int PLX_HOST_EVENT_PAUSE = 1;
    public const uint PLX_HOST_EVENT_RESUME = 2;
    public const int PLX_HOST_EVENT_PLAYER_ERROR = 24;
    public const int PLX_HOST_PLAYER_VERB_CLOSE = 4;
}
[UnmanagedFunctionPointer(CallingConvention.Cdecl)]
internal delegate void PlxHostTask(IntPtr arg);
[UnmanagedFunctionPointer(CallingConvention.Cdecl)]
internal delegate void PlxOnStopped(int code, int clean);
[UnmanagedFunctionPointer(CallingConvention.Cdecl)]
internal delegate int PlxRunOnHost(IntPtr task, IntPtr arg);
[UnmanagedFunctionPointer(CallingConvention.Cdecl)]
internal delegate int PlxPlayerOpen(uint epoch, IntPtr uri, int x, int y, int w, int h);
[UnmanagedFunctionPointer(CallingConvention.Cdecl)]
internal delegate int PlxPlayerVerb(uint epoch, uint verb, long arg0, long arg1);
[StructLayout(LayoutKind.Sequential)]
internal struct PlxHostApi
{
    public uint Size;
    public uint AbiVersion;
    public uint Flags;
    public uint Reserved;
    public IntPtr OnStopped;
    public IntPtr RunOnHost;
    public IntPtr PlayerOpen;
    public IntPtr PlayerVerb;
}
[StructLayout(LayoutKind.Sequential)]
internal struct PlxHostEvent { public uint Size; public uint Kind; public uint Epoch; public uint Reserved; public long A; public long B; }
"""

READELF_D = """
Dynamic section at offset 0x1000 contains 20 entries:
  Tag        Type                         Name/Value
 0x0000000000000001 (NEEDED)             Shared library: [libGLESv2.so.2]
 0x0000000000000001 (NEEDED)             Shared library: [libgcc_s.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [ld-linux-x86-64.so.2]
 0x000000000000000e (SONAME)             Library soname: [libplx.so]
"""

READELF_SYMS = """
Symbol table '.dynsym' contains 8 entries:
   Num:    Value          Size Type    Bind   Vis      Ndx Name
     0: 0000000000000000     0 NOTYPE  LOCAL  DEFAULT  UND
     1: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND memcpy@GLIBC_2.14 (2)
     2: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND glClear
     3: 0000000000000000     0 NOTYPE  WEAK   DEFAULT  UND __gmon_start__
     4: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND _Unwind_Resume@GCC_3.0 (3)
     5: 0000000000001000    40 FUNC    GLOBAL DEFAULT   12 plx_host_start
     6: 0000000000001100    40 FUNC    GLOBAL DEFAULT   12 plx_host_post
     7: 0000000000001200    40 FUNC    GLOBAL DEFAULT   12 plx_host_stop
"""

NM = """
0000000000002000 t TTF_Init
0000000000002100 t TTF_OpenFont
0000000000002200 t TTF_RenderUTF8_Blended
0000000000002300 t FT_Init_FreeType
0000000000002400 t SDL_FreeSurface
0000000000001000 T plx_host_start
"""


def verify(**overrides):
    args = dict(readelf_d=READELF_D, readelf_syms=READELF_SYMS, nm_local=NM, header_text=HEADER, cs_text=CSHARP, max_version=checker.DEFAULT_MAX_GLIBC)
    args.update(overrides)
    return checker.verify_object(**args)


class ArmLink(unittest.TestCase):
    header = "  Class: ELF32\n  Machine: ARM\n  Flags: 0x5000200, Version5 EABI, soft-float ABI\n"

    def check(self, **overrides):
        args = dict(arch="armv7", readelf_h=self.header, max_version="2.30",
                    readelf_d=READELF_D.replace("ld-linux-x86-64.so.2", "ld-linux.so.3"))
        args.update(overrides)
        return verify(**args)

    def test_an_eabi5_soft_float_elf_with_arm_loader_passes(self):
        self.assertEqual(self.check(), [])

    def test_wrong_class_float_abi_and_loader_fail(self):
        self.assertTrue(any("ELF32" in p for p in self.check(readelf_h=self.header.replace("ELF32", "ELF64"))))
        self.assertTrue(any("soft-float" in p for p in self.check(readelf_h=self.header.replace("soft-float", "hard-float"))))
        for loader in ("ld-linux-x86-64.so.2", "ld-linux-armhf.so.3"):
            self.assertTrue(any(loader in p for p in self.check(readelf_d=READELF_D.replace("ld-linux-x86-64.so.2", loader))))

    def test_arm_ceiling_and_weak_reference_fallback(self):
        self.assertTrue(any("GLIBC_2.31" in p for p in self.check(readelf_syms=READELF_SYMS.replace("2.14", "2.31"))))
        weak = READELF_SYMS.replace("__gmon_start__", "__clock_gettime64")
        self.assertEqual(self.check(readelf_syms=weak), [])
        self.assertTrue(any("__clock_gettime64" in p for p in self.check(readelf_syms=weak.replace("WEAK", "GLOBAL"))))

    def test_sdk_requires_exact_versions_from_needed_sonames(self):
        symbols = checker.dynsyms(READELF_SYMS)
        reference = {"libraries": {"libc.so.6": {"symbols": ["memcpy@GLIBC_2.14"]},
                                  "libGLESv2.so.2": {"symbols": ["glClear"]},
                                  "libgcc_s.so.1": {"symbols": ["_Unwind_Resume@GCC_3.0"]}}}
        needed = list(reference["libraries"])
        self.assertEqual(checker.verify_inventory(needed, symbols, reference), [])
        problems = checker.verify_inventory(["libc.so.6", "ld-linux.so.3"], symbols, reference)
        self.assertIn("Tizen 6.0 SDK has no ld-linux.so.3", problems)
        self.assertIn("Tizen 6.0 SDK has no export for glClear", problems)
        symbols[0]["version"] = "GLIBC_2.12"
        self.assertIn("Tizen 6.0 SDK has no export for memcpy@GLIBC_2.12",
                      checker.verify_inventory(needed, symbols, reference))
        symbols[0]["bind"] = "WEAK"
        self.assertIn("Tizen 6.0 SDK has no export for memcpy@GLIBC_2.12",
                      checker.verify_inventory(needed, symbols, reference))


class TextParsers(unittest.TestCase):
    def test_header_functions_are_the_declarations_only(self):
        self.assertEqual(checker.header_functions(HEADER), ["plx_host_start", "plx_host_post", "plx_host_stop"])

    def test_the_real_header_has_four_functions_and_three_structs(self):
        real = (HERE.parent / "rust-modules/platform-tizen/include/plx_host.h").read_text()
        self.assertEqual(checker.header_functions(real), ["plx_host_start", "plx_host_post", "plx_host_post_cue", "plx_host_stop"])
        self.assertEqual(checker.header_struct_names(real), ["PlxHostApi", "PlxHostEvent", "PlxHostCue"])
        self.assertEqual([n for _, n in checker.header_struct(real, "PlxHostCue")],
                         ["size", "epoch", "position_ms", "duration_ms", "text", "len", "reserved"])
        self.assertEqual([n for _, n in checker.header_struct(real, "PlxHostApi")],
                         ["size", "abi_version", "flags", "reserved", "on_stopped", "run_on_host", "player_open", "player_verb"])
        self.assertEqual(checker.header_defines(real)["PLX_HOST_E_FULL"], -6)

    def test_the_shipped_host_and_the_shipped_header_agree(self):
        """THE gate of the contract: tizen/host/PlxHost/Program.cs against rust-modules/platform-tizen/include/plx_host.h, as they are."""
        header = (HERE.parent / "rust-modules/platform-tizen/include/plx_host.h").read_text()
        host = (HERE.parent / "tizen/host/PlxHost/Program.cs").read_text()
        self.assertEqual(checker.check_abi(header, host), [])

    def test_a_pointer_returning_function_is_a_declaration(self):
        self.assertEqual(checker.header_functions("const char *plx_host_version(void);\nchar* plx_host_other(void);"), ["plx_host_version", "plx_host_other"])

    def test_csharp_dllimports_resolve_the_library_constant(self):
        imports = checker.csharp_dllimports(CSHARP)
        self.assertEqual(imports, [("libplx.so", "plx_host_start"), ("libplx.so", "plx_host_post"), ("libplx.so", "plx_host_stop"),
                                   ("libdl.so.2", "dlopen")])
        self.assertEqual(checker.csharp_signatures(CSHARP, "libplx.so"),
                         {"plx_host_start": ("int", 2), "plx_host_post": ("int", 1), "plx_host_stop": ("void", 0)})
        self.assertEqual(checker.header_signatures(HEADER), {"plx_host_start": ("int", 2), "plx_host_post": ("int", 1), "plx_host_stop": ("void", 0)})
        self.assertEqual([n for _, n in checker.csharp_dllimports(CSHARP, "libplx.so")], ["plx_host_start", "plx_host_post", "plx_host_stop"])

    def test_abi_agrees(self):
        self.assertEqual(checker.check_abi(HEADER, CSHARP), [])

    def test_a_cue_struct_that_drifts_from_the_header_is_named(self):
        """The cue (plx_host_post_cue) is marshalled by value like the event: a field the host lays out differently fails the check."""
        real = (HERE.parent / "rust-modules/platform-tizen/include/plx_host.h").read_text()
        host = (HERE.parent / "tizen/host/PlxHost/Program.cs").read_text()
        drifted = host.replace("public uint Len;", "public int Len;")
        self.assertNotEqual(drifted, host)
        problems = checker.check_abi(real, drifted)
        self.assertTrue(any("PlxHostCue" in p for p in problems), problems)

    def test_abi_names_a_changed_signature(self):
        problems = checker.check_abi(HEADER.replace("void plx_host_stop(void);", "void plx_host_stop(int code);"), CSHARP)
        self.assertTrue(any("plx_host_stop" in p and "parameter" in p for p in problems), problems)
        problems = checker.check_abi(HEADER.replace("int32_t plx_host_post", "void plx_host_post"), CSHARP)
        self.assertTrue(any("plx_host_post" in p and "returns" in p for p in problems), problems)

    def test_abi_names_a_table_whose_fields_differ(self):
        for bad in (CSHARP.replace("public uint Flags;\n    public uint Reserved;", "public uint Reserved;\n    public uint Flags;"),
                    CSHARP.replace("public IntPtr RunOnHost;", "public int RunOnHost;"),
                    CSHARP.replace("public IntPtr OnStopped;\n", ""),
                    CSHARP.replace("public uint Kind;", "public uint Type;")):
            problems = checker.check_abi(HEADER, bad)
            self.assertTrue(any(p.startswith("struct Plx") for p in problems), (bad, problems))

    def test_abi_names_a_constant_that_differs_or_is_missing(self):
        problems = checker.check_abi(HEADER, CSHARP.replace("PLX_HOST_E_ARGS = -1", "PLX_HOST_E_ARGS = -2"))
        self.assertTrue(any("PLX_HOST_E_ARGS is -2" in p for p in problems), problems)
        problems = checker.check_abi(HEADER, CSHARP.replace("PLX_HOST_EVENT_PAUSE = 1;", ""))
        self.assertTrue(any("PLX_HOST_EVENT_PAUSE" in p and "does not declare" in p for p in problems), problems)
        problems = checker.check_abi(HEADER, CSHARP.replace("PLX_HOST_E_ARGS = -1", "PLX_HOST_E_NEW = 7"))
        self.assertTrue(any("PLX_HOST_E_NEW" in p for p in problems), problems)

    def test_abi_names_a_64_bit_field_declared_as_a_pointer_or_32_bit(self):
        for bad in (CSHARP.replace("public long A;", "public IntPtr A;"), CSHARP.replace("public long B;", "public int B;")):
            problems = checker.check_abi(HEADER, bad)
            self.assertTrue(any(p.startswith("struct PlxHostEvent") for p in problems), (bad, problems))

    def test_abi_names_a_delegate_whose_widths_differ_or_is_missing(self):
        problems = checker.check_abi(HEADER, CSHARP.replace("long arg0, long arg1", "int arg0, long arg1"))
        self.assertTrue(any("delegate PlxPlayerVerb" in p for p in problems), problems)
        problems = checker.check_abi(HEADER, CSHARP.replace("uint epoch, IntPtr uri, int x", "uint epoch, int x"))
        self.assertTrue(any("delegate PlxPlayerOpen" in p for p in problems), problems)
        problems = checker.check_abi(HEADER, CSHARP.replace("internal delegate int PlxPlayerOpen(uint epoch, IntPtr uri, int x, int y, int w, int h);", ""))
        self.assertTrue(any("PlxPlayerOpen" in p and "declares no" in p for p in problems), problems)

    def test_abi_requires_every_event_kind_and_verb_the_header_defines(self):
        for name in ("PLX_HOST_EVENT_PLAYER_ERROR = 24;", "PLX_HOST_PLAYER_VERB_CLOSE = 4;"):
            problems = checker.check_abi(HEADER, CSHARP.replace(name, ""))
            self.assertTrue(any(name.split(" ")[0] in p and "does not declare" in p for p in problems), problems)

    def test_abi_names_a_library_that_is_not_the_soname(self):
        problems = checker.check_abi(HEADER, CSHARP.replace('Lib = "libplx.so"', 'Lib = "plx"'))
        self.assertTrue(any("soname" in p for p in problems), problems)

    def test_abi_names_a_function_the_host_does_not_import(self):
        problems = checker.check_abi(HEADER + "int32_t plx_host_extra(void);\n", CSHARP)
        self.assertEqual(len(problems), 1)
        self.assertIn("plx_host_extra", problems[0])

    def test_abi_names_a_function_the_header_lacks(self):
        problems = checker.check_abi(HEADER.replace("void plx_host_stop(void);", ""), CSHARP)
        self.assertTrue(any("plx_host_stop" in p for p in problems), problems)

    def test_map_has_exactly_the_header_names_global(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "plx.map"
            checker.write_map(checker.header_functions(HEADER), out)
            self.assertEqual(out.read_text(), "{\n  global:\n    plx_host_post;\n    plx_host_start;\n    plx_host_stop;\n  local:\n    *;\n};\n")


class BinutilsParsers(unittest.TestCase):
    def test_needed_and_soname(self):
        needed, soname = checker.needed_and_soname(READELF_D)
        self.assertEqual(needed, ["libGLESv2.so.2", "libgcc_s.so.1", "libc.so.6", "ld-linux-x86-64.so.2"])
        self.assertEqual(soname, "libplx.so")

    def test_dynsyms_split_name_and_version(self):
        rows = checker.dynsyms(READELF_SYMS)
        memcpy = next(r for r in rows if r["name"] == "memcpy")
        self.assertEqual((memcpy["version"], memcpy["ndx"]), ("GLIBC_2.14", "UND"))
        self.assertEqual(next(r for r in rows if r["name"] == "plx_host_stop")["ndx"], "12")

    def test_max_glibc_is_numeric_not_lexical(self):
        rows = [{"version": "GLIBC_2.9"}, {"version": "GLIBC_2.14"}, {"version": "GCC_3.0"}, {"version": ""}]
        self.assertEqual(checker.max_glibc(rows), "2.14")
        self.assertIsNone(checker.max_glibc([{"version": ""}]))


class VerifyRules(unittest.TestCase):
    def test_clean_library_passes(self):
        self.assertEqual(verify(), [])

    def test_a_dynamic_sdl_is_refused(self):
        problems = verify(readelf_d=READELF_D + " 0x0000000000000001 (NEEDED)             Shared library: [libSDL2-2.0.so.0]\n")
        self.assertTrue(any("allowlist" in p and "libSDL2-2.0.so.0" in p for p in problems), problems)

    def test_missing_gles_is_refused(self):
        problems = verify(readelf_d=READELF_D.replace("libGLESv2.so.2", "libm.so.6"))
        self.assertTrue(any("lacks libGLESv2.so.2" in p for p in problems), problems)

    def test_wrong_soname_is_refused(self):
        self.assertTrue(any("SONAME" in p for p in verify(readelf_d=READELF_D.replace("[libplx.so]", "[libother.so]"))))

    def test_text_relocation_is_refused(self):
        self.assertTrue(any("text relocations" in p for p in verify(text_relocations=True)))

    def test_an_unresolved_sdl_symbol_is_refused(self):
        syms = READELF_SYMS + "     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND SDL_Init\n"
        problems = verify(readelf_syms=syms)
        self.assertTrue(any("SDL_Init" in p and "undefined" in p for p in problems), problems)

    def test_a_versioned_gl_name_is_not_the_loaders_to_answer(self):
        # `glClear` unversioned is libGLESv2's; a `gl*` WITH a version would be something else's
        syms = READELF_SYMS + "     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND glFoo@VER_1 (4)\n"
        self.assertTrue(any("glFoo@VER_1" in p for p in verify(readelf_syms=syms)))

    def test_an_extra_export_is_refused(self):
        syms = READELF_SYMS + "     8: 0000000000003000    10 FUNC    GLOBAL DEFAULT   12 rust_eh_personality\n"
        problems = verify(readelf_syms=syms)
        self.assertTrue(any("rust_eh_personality" in p for p in problems), problems)

    def test_a_leaked_sdl_export_is_named(self):
        syms = READELF_SYMS + "     8: 0000000000003000    10 FUNC    GLOBAL DEFAULT   12 SDL_Quit\n"
        self.assertTrue(any("dynamic symbol table" in p and "SDL_Quit" in p for p in verify(readelf_syms=syms)))

    def test_a_missing_export_is_refused(self):
        syms = READELF_SYMS.replace("plx_host_stop", "plx_host_zzz")
        self.assertTrue(any("not the header's functions" in p for p in verify(readelf_syms=syms)))

    def test_static_sdl_must_be_inside(self):
        problems = verify(nm_local=NM.replace("TTF_OpenFont", "other"))
        self.assertTrue(any("TTF_OpenFont" in p and "missing from the link" in p for p in problems), problems)

    def test_glibc_ceiling(self):
        syms = READELF_SYMS + "     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND pidfd_open@GLIBC_2.39 (5)\n"
        self.assertEqual(verify(readelf_syms=syms, max_version="2.39"), [])
        problems = verify(readelf_syms=syms, max_version="2.38")
        self.assertTrue(any("GLIBC_2.39 exceeds" in p for p in problems), problems)
        self.assertEqual(verify(readelf_syms=syms, max_version="2.38", allow_new_glibc=True), [])

    def test_an_es3_gl_import_is_refused(self):
        # glBindVertexArray is OpenGL ES 3.0 (the desktop simulator's path): the television's libGLESv2 may not answer it, and BIND_NOW makes
        # one missing name the whole library's dlopen failure
        for name in ("glBindVertexArray", "glBlitFramebuffer", "glGenVertexArrays", "glTexImage3D"):
            syms = READELF_SYMS + f"     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND {name}\n"
            problems = verify(readelf_syms=syms)
            self.assertTrue(any(name in p and "allowlist" in p for p in problems), (name, problems))

    def test_every_gl_function_the_renderer_calls_on_the_tizen_build_is_es2_core(self):
        # the application declares its GL externs in gfx.rs and surface.rs; the ones behind `sim` are the simulator's (the blit; the VAO externs are the desktop platform's own and are not in these files)
        root = Path(__file__).resolve().parent.parent / "rust-modules"
        declared = set()
        for path in list(root.glob("gfx/src/*.rs")) + [root / "base/src/surface.rs"]:
            text = path.read_text(encoding="utf-8")
            # drop every item that follows a `#[cfg(feature = "sim")]` attribute: the next `extern "C" {...}` block or `fn ...}`
            text = re.sub(r'#\[cfg\(feature = "sim"\)\]\s*(?:pub\s+)?(?:unsafe\s+)?(?:extern "C"\s*)?(?:fn[^{]*)?\{.*?\n\}\n', "", text, flags=re.S)
            declared |= set(re.findall(r"\bfn (gl[A-Z][A-Za-z0-9]*)\s*\(", text))
        self.assertIn("glClear", declared)
        self.assertEqual(sorted(declared - checker.GLES2_CORE), [])

    def test_gles2_core_names_are_plain_gl_functions(self):
        self.assertTrue(all(re.fullmatch(r"gl[A-Z][A-Za-z0-9]*", n) for n in checker.GLES2_CORE))
        self.assertNotIn("glBindVertexArray", checker.GLES2_CORE)

    def test_glibc_private_is_refused_whatever_its_name(self):
        syms = READELF_SYMS + "     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND __libc_enable_secure@GLIBC_PRIVATE (6)\n"
        problems = verify(readelf_syms=syms)
        self.assertTrue(any("__libc_enable_secure@GLIBC_PRIVATE" in p for p in problems), problems)

    def test_static_tls_is_refused(self):
        problems = verify(static_tls=True)
        self.assertTrue(any("static TLS" in p for p in problems), problems)
        both = verify(static_tls=True, text_relocations=True)
        self.assertTrue(any("static TLS" in p for p in both) and any("text relocations" in p for p in both), both)

    def test_the_default_ceiling_is_the_emulator_images_glibc(self):
        self.assertEqual(checker.DEFAULT_MAX_GLIBC, "2.40")
        at = READELF_SYMS + "     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND memfd_create@GLIBC_2.40 (5)\n"
        self.assertEqual(verify(readelf_syms=at), [])
        over = READELF_SYMS + "     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND memfd_create@GLIBC_2.41 (5)\n"
        self.assertTrue(any("GLIBC_2.41 exceeds" in p for p in verify(readelf_syms=over)))



# The renderer (`verify --ass`): libass-plx, the plx_ass_* facade over a static font stack (ci/build-libass.py).
ASS_HEADER = """
#define PLX_ASS_ABI_VERSION 5
/* plx_ass_commented(...) in a comment is not a declaration */
typedef struct PlxAss PlxAss;
unsigned plx_ass_abi_version(void);
PlxAss *plx_ass_create(const char *default_font);
int plx_ass_text_bidi(const uint32_t *chars, int n, uint8_t *levels, int32_t *visual,
                      uint32_t *mirrored);
"""

ASS_READELF_D = """
Dynamic section at offset 0x1000 contains 20 entries:
  Tag        Type                         Name/Value
 0x0000000000000001 (NEEDED)             Shared library: [librt.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [libm.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x000000000000000e (SONAME)             Library soname: [libass-plx-host.so.0]
"""

ASS_READELF_SYMS = """
Symbol table '.dynsym' contains 8 entries:
   Num:    Value          Size Type    Bind   Vis      Ndx Name
     0: 0000000000000000     0 NOTYPE  LOCAL  DEFAULT  UND
     1: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND memcpy@GLIBC_2.14 (2)
     2: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND clock_gettime@GLIBC_2.17 (3)
     3: 0000000000000000     0 NOTYPE  WEAK   DEFAULT  UND __gmon_start__
     4: 0000000000000000     0 FUNC    WEAK   DEFAULT  UND __cxa_finalize@GLIBC_2.2.5 (4)
     5: 0000000000001000    40 FUNC    GLOBAL DEFAULT   12 plx_ass_abi_version
     6: 0000000000001100    40 FUNC    GLOBAL DEFAULT   12 plx_ass_create
     7: 0000000000001200    40 FUNC    GLOBAL DEFAULT   12 plx_ass_text_bidi
"""

ARM_HEADER = "  Class: ELF32\n  Machine: ARM\n  Flags: 0x5000200, Version5 EABI, soft-float ABI\n"


def verify_ass(**overrides):
    args = dict(readelf_d=ASS_READELF_D, readelf_syms=ASS_READELF_SYMS, header_text=ASS_HEADER, max_version=checker.DEFAULT_MAX_GLIBC)
    args.update(overrides)
    return checker.verify_ass_object(**args)


def arm_ass(**overrides):
    args = dict(arch="armv7", readelf_h=ARM_HEADER, max_version="2.30",
                readelf_d=ASS_READELF_D.replace("libass-plx-host.so.0", "libass-plx.so.0")
                + " 0x00000001 (NEEDED)             Shared library: [ld-linux.so.3]\n")
    args.update(overrides)
    return verify_ass(**args)


class RendererRules(unittest.TestCase):
    """The package's second native library: self-contained, exporting only its facade, under the same glibc ceiling."""

    def test_a_self_contained_renderer_passes_on_both_architectures(self):
        self.assertEqual(verify_ass(), [])
        self.assertEqual(arm_ass(), [])

    def test_the_header_parser_reads_declarations_not_comments(self):
        self.assertEqual(checker.ass_header_functions(ASS_HEADER), ["plx_ass_abi_version", "plx_ass_create", "plx_ass_text_bidi"])

    def test_the_real_header_declares_the_facade_the_rust_loaders_bind(self):
        declared = set(checker.ass_header_functions((HERE.parent / "include/ass.h").read_text(encoding="utf-8")))
        bound = set()
        for path in ("rust-modules/media/src/player/ass.rs", "rust-modules/gfx/src/rtl.rs"):
            text = (HERE.parent / path).read_text(encoding="utf-8")
            block = text[text.index("plx_base::dynlib! {"):]
            block = block[:block.index("\n}\n")]
            bound |= set(re.findall(r"\bfn (plx_ass_[a-z0-9_]+)\s*\(", block))
        self.assertIn("plx_ass_text_bidi", bound)
        self.assertEqual(sorted(bound - declared), [], "a function the application binds is not in include/ass.h")

    def test_a_firmware_font_library_in_dt_needed_is_refused(self):
        for lib in ("libfreetype.so.6", "libharfbuzz.so.0", "libfribidi.so.0", "libass.so.9", "libGLESv2.so.2", "libstdc++.so.6"):
            extra = ASS_READELF_D + f" 0x0000000000000001 (NEEDED)             Shared library: [{lib}]\n"
            problems = verify_ass(readelf_d=extra)
            self.assertTrue(any(lib in p and "DT_NEEDED" in p for p in problems), (lib, problems))

    def test_the_soname_must_be_the_one_the_application_opens_on_that_architecture(self):
        swapped = ASS_READELF_D.replace("libass-plx-host.so.0", "libass-plx.so.0")
        self.assertTrue(any("SONAME" in p and "libass-plx-host.so.0" in p for p in verify_ass(readelf_d=swapped)))
        self.assertTrue(any("SONAME" in p and "libass-plx.so.0" in p
                            for p in arm_ass(readelf_d=ASS_READELF_D + " 0x00000001 (NEEDED)             Shared library: [ld-linux.so.3]\n")))

    def test_a_leaked_stack_symbol_or_a_missing_facade_function_is_named(self):
        leaked = ASS_READELF_SYMS + "     8: 0000000000001300    40 FUNC    GLOBAL DEFAULT   12 FT_Init_FreeType\n"
        self.assertTrue(any("FT_Init_FreeType" in p for p in verify_ass(readelf_syms=leaked)))
        weak = ASS_READELF_SYMS + "     8: 0000000000001300    40 FUNC    WEAK   DEFAULT   12 hb_shape\n"
        self.assertTrue(any("hb_shape" in p for p in verify_ass(readelf_syms=weak)))
        absent = ASS_READELF_SYMS.replace("plx_ass_text_bidi", "plx_ass_text_bidx")
        problems = verify_ass(readelf_syms=absent)
        self.assertTrue(any("plx_ass_text_bidi" in p and "plx_ass_text_bidx" in p for p in problems), problems)
        self.assertTrue(any("declares no" in p for p in verify_ass(header_text="/* nothing */")))

    def test_an_undefined_symbol_outside_the_c_runtime_is_refused(self):
        for row in ("FT_New_Face", "glClear", "__libc_enable_secure@GLIBC_PRIVATE (6)"):
            syms = ASS_READELF_SYMS + f"     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND {row}\n"
            problems = verify_ass(readelf_syms=syms)
            self.assertTrue(any(row.split(" ")[0] in p and "undefined" in p for p in problems), (row, problems))

    def test_the_glibc_ceiling_and_the_arm_abi_apply_to_the_renderer_too(self):
        over = ASS_READELF_SYMS + "     8: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND memfd_create@GLIBC_2.41 (5)\n"
        self.assertTrue(any("GLIBC_2.41 exceeds" in p for p in verify_ass(readelf_syms=over)))
        self.assertEqual(verify_ass(readelf_syms=over, allow_new_glibc=True), [])
        self.assertTrue(any("GLIBC_2.31" in p for p in arm_ass(readelf_syms=ASS_READELF_SYMS.replace("2.17", "2.31"))))
        self.assertTrue(any("soft-float" in p for p in arm_ass(readelf_h=ARM_HEADER.replace("soft-float", "hard-float"))))
        self.assertTrue(any("ELF32" in p for p in arm_ass(readelf_h=ARM_HEADER.replace("ELF32", "ELF64"))))

    def test_text_relocations_and_static_tls_are_refused(self):
        problems = verify_ass(text_relocations=True, static_tls=True)
        self.assertTrue(any("text relocations" in p for p in problems) and any("static TLS" in p for p in problems), problems)

    def test_the_arm_renderer_is_held_to_the_tizen60_inventory(self):
        reference = {"libraries": {"libc.so.6": {"symbols": ["memcpy@GLIBC_2.14", "__cxa_finalize@GLIBC_2.2.5"]},
                                  "libm.so.6": {"symbols": []}, "librt.so.1": {"symbols": ["clock_gettime@GLIBC_2.17"]},
                                  "ld-linux.so.3": {"symbols": []}}}
        needed, _ = checker.needed_and_soname(ASS_READELF_D)
        self.assertEqual(checker.verify_inventory(needed, checker.dynsyms(ASS_READELF_SYMS), reference), [])
        del reference["libraries"]["librt.so.1"]
        problems = checker.verify_inventory(needed, checker.dynsyms(ASS_READELF_SYMS), reference)
        self.assertTrue(any("librt.so.1" in p for p in problems) and any("clock_gettime@GLIBC_2.17" in p for p in problems), problems)

    def test_the_command_line_takes_the_renderer_with_its_header_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            header, cs, so = Path(tmp) / "h", Path(tmp) / "c", Path(tmp) / "s"
            header.write_text(HEADER)
            cs.write_text(CSHARP)
            so.write_bytes(b"")
            self.assertEqual(checker.main(["abi", "--header", str(header), "--host-cs", str(cs)]), 0)
            code = checker.main(["verify", str(so), "--header", str(header), "--host-cs", str(cs), "--ass", str(so)])
            self.assertEqual(code, 1)

    def test_the_makefile_verifies_and_stages_the_renderer(self):
        mk = (HERE.parent / "mk/platform-tizen.mk").read_text(encoding="utf-8")
        verify_line = mk[mk.index("TIZEN_VERIFY ="):mk.index("\ntizen-verify:\n")]
        self.assertIn("--ass $(TIZEN_ASS) --ass-header $(TIZEN_ASS_HEADER)", verify_line)
        self.assertIn("--ffmpeg $(TIZEN_BUILD)", verify_line)
        self.assertIn("TIZEN_ASS_HEADER   = include/ass.h", mk)
        for arch, name in (("armv7", "libass-plx.so.0"), ("x86_64", "libass-plx-host.so.0")):
            self.assertEqual(checker.ASS_SONAMES[arch], name)
        self.assertEqual(mk.count("TIZEN_ASS_NAME     = libass-plx.so.0"), 1)
        self.assertEqual(mk.count("TIZEN_ASS_NAME     = libass-plx-host.so.0"), 1)
        self.assertIn("tizen-so: tizen-sdl tizen-libass tizen-ffmpeg", mk)
        for goal in ("package.py stage --so $(TIZEN_SO) --ass $(TIZEN_ASS) --ffmpeg-dir $(TIZEN_BUILD)",
                     "package.py tpk --so $(TIZEN_SO) --ass $(TIZEN_ASS) --ffmpeg-dir $(TIZEN_BUILD)",
                     "--ass tizen/out/nightly/$(TIZEN_ARCH)/$(TIZEN_ASS_NAME) --ffmpeg-dir tizen/out/nightly/$(TIZEN_ARCH)"):
            self.assertIn(goal, mk)


AVUTIL_READELF_D = """
Dynamic section at offset 0x1000 contains 10 entries:
 0x0000000000000001 (NEEDED)             Shared library: [libm.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [libpthread.so.0]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x000000000000000e (SONAME)             Library soname: [libavutil-plx.so.61]
"""

AVCODEC_READELF_D = """
Dynamic section at offset 0x1000 contains 10 entries:
 0x0000000000000001 (NEEDED)             Shared library: [libavutil-plx.so.61]
 0x0000000000000001 (NEEDED)             Shared library: [libm.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [libz.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x000000000000000e (SONAME)             Library soname: [libavcodec-plx.so.63]
"""

AVFORMAT_READELF_D = """
Dynamic section at offset 0x1000 contains 10 entries:
 0x0000000000000001 (NEEDED)             Shared library: [libavcodec-plx.so.63]
 0x0000000000000001 (NEEDED)             Shared library: [libavutil-plx.so.61]
 0x0000000000000001 (NEEDED)             Shared library: [libz.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x000000000000000e (SONAME)             Library soname: [libavformat-plx.so.63]
"""

AVUTIL_READELF_SYMS = """
Symbol table '.dynsym' contains 6 entries:
   Num:    Value          Size Type    Bind   Vis      Ndx Name
     0: 0000000000000000     0 NOTYPE  LOCAL  DEFAULT  UND
     1: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND memcpy@GLIBC_2.14 (2)
     2: 0000000000000000     0 NOTYPE  WEAK   DEFAULT  UND __gmon_start__
     3: 0000000000001000    40 FUNC    GLOBAL DEFAULT   12 av_malloc@@LIBAVUTIL_PLX_61
     4: 0000000000001100    40 FUNC    GLOBAL DEFAULT   12 av_frame_alloc@@LIBAVUTIL_PLX_61
"""

AVCODEC_READELF_SYMS = """
Symbol table '.dynsym' contains 6 entries:
   Num:    Value          Size Type    Bind   Vis      Ndx Name
     0: 0000000000000000     0 NOTYPE  LOCAL  DEFAULT  UND
     1: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND av_malloc@LIBAVUTIL_PLX_61 (3)
     2: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND inflate
     3: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND memcpy@GLIBC_2.14 (2)
     4: 0000000000002000    40 FUNC    GLOBAL DEFAULT   12 avcodec_find_decoder@@LIBAVCODEC_PLX_63
"""

AVFORMAT_READELF_SYMS = """
Symbol table '.dynsym' contains 7 entries:
   Num:    Value          Size Type    Bind   Vis      Ndx Name
     0: 0000000000000000     0 NOTYPE  LOCAL  DEFAULT  UND
     1: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND av_frame_alloc@LIBAVUTIL_PLX_61 (3)
     2: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND avcodec_find_decoder@LIBAVCODEC_PLX_63 (4)
     3: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND inflateValidate@ZLIB_1.2.9 (5)
     4: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND inflateEnd
     5: 0000000000003000    40 FUNC    GLOBAL DEFAULT   12 avformat_open_input@@LIBAVFORMAT_PLX_63
"""


def make_ffmpeg_objects(arch="x86_64"):
    hdr = ARM_HEADER if arch == "armv7" else "  Class: ELF64\n  Machine: Advanced Micro Devices X86-64\n"
    glibc = "GLIBC_2.4" if arch == "armv7" else "GLIBC_2.14"
    return {
        "libavutil-plx.so.61": {"readelf_h": hdr, "readelf_d": AVUTIL_READELF_D,
                                "readelf_syms": AVUTIL_READELF_SYMS.replace("GLIBC_2.14", glibc)},
        "libavcodec-plx.so.63": {"readelf_h": hdr, "readelf_d": AVCODEC_READELF_D,
                                 "readelf_syms": AVCODEC_READELF_SYMS.replace("GLIBC_2.14", glibc)},
        "libavformat-plx.so.63": {"readelf_h": hdr, "readelf_d": AVFORMAT_READELF_D, "readelf_syms": AVFORMAT_READELF_SYMS},
    }


class FfmpegRules(unittest.TestCase):
    """Bundled FFmpeg trio (`verify --ffmpeg`): three SONAMEs, no swscale, cross-trio symbol checks, zlib + glibc."""

    def test_trio_passes_on_x86_64_and_armv7_with_sdk_inventory(self):
        self.assertEqual(checker.verify_ffmpeg_objects(make_ffmpeg_objects("x86_64"), max_version="2.40", arch="x86_64"), [])
        import json
        ref = json.loads((HERE / "testdata/tizen60-armv7-abi.json").read_text())
        self.assertEqual(checker.verify_ffmpeg_objects(make_ffmpeg_objects("armv7"), max_version="2.30", arch="armv7", reference=ref), [])

    def test_libz_is_still_rejected_on_libplx_so(self):
        problems = verify(readelf_d=READELF_D + " 0x0000000000000001 (NEEDED)             Shared library: [libz.so.1]\n")
        self.assertTrue(any("allowlist" in p and "libz.so.1" in p for p in problems), problems)

    def test_unexpected_dt_needed_on_ffmpeg_is_refused(self):
        objs = make_ffmpeg_objects()
        objs["libavcodec-plx.so.63"]["readelf_d"] += " 0x0000000000000001 (NEEDED)             Shared library: [libx264.so.164]\n"
        problems = checker.verify_ffmpeg_objects(objs, max_version="2.40")
        self.assertTrue(any("libavcodec-plx.so.63" in p and "libx264.so.164" in p for p in problems), problems)
        # Upstream inversion: avutil cannot depend on avcodec
        objs = make_ffmpeg_objects()
        objs["libavutil-plx.so.61"]["readelf_d"] += " 0x0000000000000001 (NEEDED)             Shared library: [libavcodec-plx.so.63]\n"
        problems = checker.verify_ffmpeg_objects(objs, max_version="2.40")
        self.assertTrue(any("libavutil-plx.so.61" in p and "libavcodec-plx.so.63" in p for p in problems), problems)

    def test_missing_cross_trio_av_symbol_is_refused(self):
        objs = make_ffmpeg_objects()
        objs["libavformat-plx.so.63"]["readelf_syms"] += "     6: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND av_missing_fn@LIBAVUTIL_PLX_61 (3)\n"
        problems = checker.verify_ffmpeg_objects(objs, max_version="2.40")
        self.assertTrue(any("av_missing_fn@LIBAVUTIL_PLX_61" in p for p in problems), problems)

    def test_textrel_and_static_tls_are_refused(self):
        objs = make_ffmpeg_objects()
        objs["libavcodec-plx.so.63"]["text_relocations"] = True
        objs["libavformat-plx.so.63"]["static_tls"] = True
        problems = checker.verify_ffmpeg_objects(objs, max_version="2.40")
        self.assertTrue(any("libavcodec-plx.so.63" in p and "text relocations" in p for p in problems), problems)
        self.assertTrue(any("libavformat-plx.so.63" in p and "static TLS" in p for p in problems), problems)

    def test_glibc_ceiling_and_wrong_soname_are_refused(self):
        objs = make_ffmpeg_objects("armv7")
        objs["libavformat-plx.so.63"]["readelf_syms"] += "     6: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND pidfd_open@GLIBC_2.31 (2)\n"
        problems = checker.verify_ffmpeg_objects(objs, max_version="2.30", arch="armv7")
        self.assertTrue(any("GLIBC_2.31 exceeds" in p for p in problems), problems)
        objs = make_ffmpeg_objects()
        objs["libavutil-plx.so.61"]["readelf_d"] = AVUTIL_READELF_D.replace("[libavutil-plx.so.61]", "[libavutil.so.61]")
        problems = checker.verify_ffmpeg_objects(objs, max_version="2.40")
        self.assertTrue(any("SONAME" in p and "libavutil-plx.so.61" in p for p in problems), problems)

    def test_swscale_in_ffmpeg_dir_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "libswscale-plx.so.10").write_bytes(b"\x7fELF")
            problems = checker.verify_ffmpeg_dir(d, "x86_64", "readelf", "2.40", None)
            self.assertTrue(any("libswscale-plx.so.10" in p for p in problems), problems)

    def test_tizen60_abi_reference_includes_real_libz_exports(self):
        import json
        ref = json.loads((HERE / "testdata/tizen60-armv7-abi.json").read_text())
        self.assertIn("libz.so.1", ref["libraries"])
        zsyms = set(ref["libraries"]["libz.so.1"]["symbols"])
        self.assertTrue({"inflate", "inflateEnd", "inflateInit2_", "inflateReset", "inflateValidate@ZLIB_1.2.9"} <= zsyms)
        self.assertNotIn("libz.so.1", checker.NEEDED_ALLOWED)

    def test_o5_size_ceilings_accept_measured_and_refuse_overrun(self):
        # Measured PR #1860 (run 51672278607) baselines with TIZEN_FEED=1 enabled.
        self.assertIsNone(checker.check_so_size("x86_64", "tvdev", 49_519_848))
        self.assertIsNone(checker.check_so_size("armv7", "release", 29_504_472))
        self.assertIsNone(checker.check_ffmpeg_total_size("x86_64", 2_195_248))
        self.assertIsNone(checker.check_ffmpeg_total_size("armv7", 2_003_940))

        self.assertIn("O5 ceiling", checker.check_so_size("armv7", "release", 32_500_001 + 1_000_000))
        self.assertIn("O5 ceiling", checker.check_so_size("x86_64", "tvdev", 55_000_001))
        self.assertIn("O5 ceiling", checker.check_ffmpeg_total_size("armv7", 2_300_001))
        self.assertIn("O5 ceiling", checker.check_ffmpeg_total_size("x86_64", 2_500_001))


if __name__ == "__main__":
    unittest.main()
