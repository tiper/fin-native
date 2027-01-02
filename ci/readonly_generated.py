"""Offline source-backed unit-enum proof; certificate changes require source review.

No Cargo, cached output, generator execution, Copy axiom or type-name exemption.
The certificate pins the entire production pipeline and include namespace, not the
language list. Its reviewed template emits unit variants in every configuration.
Only enum values are certified: LocaleContext/OnceLock and methods are not.
Assumes ordinary Cargo/Rust/std/serde execution, no external build/config/compiler
overrides, output tampering or unsafe-code/compiler unsoundness attestation.
"""
from pathlib import Path
import json
import re
from readonly_dependencies import _local_sha, _sha, _json, _manifest_paths, _configs, _workspace_hashes, WORKSPACE_HASHING

CERTIFICATE_PATH = Path(__file__).with_name('proofs') / 'platform-generated-enums.json'
CERTIFICATE_SHA256 = 'e7361ed7f96eb0ca6b4153ca020f17cbf7e317d75ba60b4a31dad67c11aa2753'
SOURCES = ['os/Cargo.toml', 'os/src/lib.rs', 'os/src/i18n/mod.rs',
           'os/build.rs', 'os/build_support/catalog.rs', 'build_support/install_identities.rs',
           'machine/src/lib.rs', 'machine/src/machine.rs']
GRAMMAR = {'Preference': {'prefix': ['System'], 'catalogue_unit_variants': True},
           'Language': {'catalogue_unit_variants': True, 'suffix': ['Pseudo']}}


MACHINE_SOURCES = ['571415d64a9885248f852b402153feedd4660acbe03606e4796c59659726049f',
                   '03a6e18f576dcbaff66c3d7405923b155302bfb2996bb373dac115ece055a5bf',
                   'd08b44dbff241962286eb7e1f85897073ba9f2f712a2ba935837f901635369a8',
                   '9b1ffb66c7ba2eb9fdffcb4bcbf0a29cda87a003cce69b16c73567c8bc0a65b0',
                   'b2794fd0febbbd98febfb45e12fedadcbb58900b02674af7f665bd15adea458d',
                   'ff378a339f0b4934a4934ab25aa4965a51a27f38d053fe19c1abb382b690ee45',
                   '1fafb56dcc9f423d7c00fd989a3f11bd21022d64d62d8f71f70e3eb97f6b4975',
                   '8f46da48c81057c28aa19524d80a585e5aa136bcdd841a1a5359a9f576bbf7b5',
                   'ee11bfb26be1bfbfb431f3c399964f8988a1abd8910dc25e5e9867051d4e800c']
MACHINE_LIB_SOURCES = ['105afdbb05fb762e6752cef260b6d928b1d828993350aaa71651f96cee0c3188',
                       'c35d39ae620b5607e7035222ab1023799adaf091d6a4f737a847dd70b26c1b36']


I18N_SOURCES = ['40a13d07a43c772b10587e510a69502684abfa1f582ce355b22fd935a8c46f45',
                '867bb41013e0016d186e699698c762685325aa02f01ebe92d39797c0a41a37e1',
                '82ee1803e4a6339772a175da2f256a7d6a313619e242f76f47c345cdd8199e92',
                '17a2cff5ffb5bf95a46a2a0c12b13c0b7a02c1f7554656fa0f59557b7afca2ec',
                '3a51ceeb41a6027d177b205a5c66ac7c4b039291cc216a6ebb4a171afff25b83',
                '9cfedcf1aa68bc126966a701a2616e4c3e63c96a1bbc2558db0969b29325a52a',
                'e2bf6873ecd8f95814780d6aadded307565d2be6b158d458fb9f240df9e2e5f7',
                'bfc9f05064533a745820ef658179be513a3f9366097fbbe3034f2aec9a76c31e',
                '89293a2ece7b5d609e9e5fe603d0de9b4f3813ae886b2758e9c9eb4ec7efd03e',
                '21a17df5ce1a0fb49259f2c94d21cefec06971660f22d3da370b3f8bf407ee86',
                # FinNative: only CONTRIBUTE_URL names the fork.
                '8ae3f8197fe891bab957a04a1e78520580d4bc938df96fcd7dfbc9eccfcb90a6']

def source_hashes(root):
    sources = {p: _local_sha((root / p).read_bytes()) for p in SOURCES}
    # Reviewed variants add navigation/press facts, Canon loops, owned commands and
    # effect/presentation contracts outside the generated declarations; the accessibility-id
    # input (By::Script, InputKind::ById and its tag-9 write_with arm, OkTap) is one more, and the newest
    # variant is a doc-only correction of FirstInGroupAnimated's arrival note. The doc-only
    # newtype producer, ten u32 invocations and canonical include namespaces are unchanged.
    if sources['machine/src/machine.rs'] not in MACHINE_SOURCES: raise ValueError('unreviewed machine source')
    sources['machine/src/machine.rs'] = MACHINE_SOURCES
    # Owned-present migration changes sibling/test modules, never the canonical machine child.
    if sources['machine/src/lib.rs'] not in MACHINE_LIB_SOURCES: raise ValueError('unreviewed machine namespace')
    sources['machine/src/lib.rs'] = MACHINE_LIB_SOURCES
    # Existing consumer variants differ in clock formatting, sim cfg or month-name tables, not include/enum identity.
    if sources['os/src/i18n/mod.rs'] not in I18N_SOURCES: raise ValueError('unreviewed include namespace')
    sources['os/src/i18n/mod.rs'] = I18N_SOURCES
    return sources

def produce_certificate(root):
    """Review all executable sources on regeneration; catalogue additions need no pin."""
    root = Path(root).resolve()
    hashes = _workspace_hashes(root, _manifest_paths(root))
    return {'schema': 'plx.readonly.generated-unit-enums.v1', 'package': 'plx_os',
            'module': 'os/src/i18n/mod.rs',
            'include': 'include!(concat!(env!("OUT_DIR"), "/languages.rs"));',
            'sources': source_hashes(root),
            'text_hashing': WORKSPACE_HASHING, 'manifests': hashes['manifests'],
            'configs': _configs(root), 'lock': hashes['lock_sha256'],
            'grammar': GRAMMAR, 'machine_newtype': 'reviewed local newtype macro emits pub struct Name(pub u32); doc attributes only',
            'review': ['build.rs -> catalog::build(locales, OUT_DIR), no cfg-dependent producer',
                       'parse_registry derives variant solely from validated ASCII tag',
                       'discover preserves validated LanguageSpec; compile sorts by row',
                       'languages_rs emits only unit variants; Pseudo cfg_attr only allows dead_code',
                       'string slots use Rust Debug escaping; numeric slots are integers',
                       'install_identities writes only install_identities.rs, never languages.rs',
                       'PLX_EXTRA_INSTALL_IDENTITIES: install_identities optionally merges extra install identities while still writing only install_identities.rs, never languages.rs',
                       'PR1366: PressRead identity/live/active and owned-present sibling/test modules; canonical machine child and doc-only u32 newtype producer unchanged',
                       'PR1385: Canon byte-feed loops inlined (impl Canon and canon_tests only, FNV-1a byte stream unchanged); newtype macro and its ten u32 invocations unchanged',
                       'UI FIFO on PR1385: AppCommandId(u64), AppCommandOutcome and generic AppCommand<F,R> appended after unchanged doc-only newtype producer and its ten u32 invocations; none certified as generated declarations',
                       'Owned runtime: HoldHintRead/Event, ModalRead, PageImageRead, Cx/Fx projections, AppEffect partition and PresentationAuthority/Receipt added outside the unchanged doc-only newtype macro and ten u32 invocations; Arc-bearing receipts and effect contracts are not certified; canonical include namespace unchanged',
                       'Simplified Chinese: catalog rows and month-name tables, plus the HUD measure\'s CJK fallback; generated enum template and include namespace unchanged',
                       'Korean: catalog rows and month-name tables, plus the Kore script tag; generated enum template and include namespace unchanged',
                       'Czech: catalog row and month-name tables; generated enum template and include namespace unchanged'],
            'assumptions': __doc__.splitlines()}




def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result: raise ValueError('duplicate catalogue key')
        result[key] = value
    return result


def language_variants(text):
    entries = json.loads(text, object_pairs_hook=unique_object)
    if not isinstance(entries, list) or not entries: raise ValueError('language array required')
    variants, tags, rows = [], set(), set()
    required = {'tag', 'native_name', 'region', 'script', 'plurals', 'row'}
    last = 0
    for item in entries:
        if not isinstance(item, dict) or not required <= set(item) or set(item) - required - {'excluded_regions'}:
            raise ValueError('language schema')
        tag = item['tag']
        if not isinstance(tag, str) or not re.fullmatch('[a-z]{2,3}', tag) or tag in {'system', 'qps', 'und'} | tags:
            raise ValueError('language tag')
        variant = tag[0].upper() + tag[1:]
        if not re.fullmatch('[A-Z][a-z]{1,2}', variant): raise ValueError('variant identifier')
        native = item['native_name']
        if not isinstance(native, str) or not native.strip() or any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in native):
            raise ValueError('native name')
        if not isinstance(item['region'], str) or not re.fullmatch(re.escape(tag) + '-[A-Z]{2}', item['region']):
            raise ValueError('region')
        if item['script'] not in ('Latn', 'Cyrl', 'Hans', 'Kore'): raise ValueError('script')
        plurals = item['plurals']
        if not isinstance(plurals, list) or any(not isinstance(p, str) for p in plurals) or len(set(plurals)) != len(plurals) or 'other' not in plurals or set(plurals) - {'zero', 'one', 'two', 'few', 'many', 'other'}:
            raise ValueError('plurals')
        excluded = item.get('excluded_regions', [])
        if not isinstance(excluded, list) or any(not isinstance(r, str) or not re.fullmatch('[A-Z]{2}', r) for r in excluded) or len(set(excluded)) != len(excluded):
            raise ValueError('excluded regions')
        row = item['row']
        if type(row) is not int or not last < row < 1000 or row in rows: raise ValueError('row')
        tags.add(tag); rows.add(row); variants.append(variant); last = row
    if 'en' not in tags: raise ValueError('English fallback required')
    return variants


def provenance(rust_modules_root, source_file):
    """Return evidence only at the exact reviewed include, never by enum name."""
    try:
        root = Path(rust_modules_root).resolve()
        path = Path(source_file)
        if not path.is_absolute(): path = root / path
        if path.resolve() not in (root / 'os/src/i18n/mod.rs', root / 'machine/src/machine.rs') or path.is_symlink(): return None
        cert = json.loads(CERTIFICATE_PATH.read_text(encoding='utf-8'))
        if _sha(_json(cert)) != CERTIFICATE_SHA256 or cert != produce_certificate(root): return None
        for relative in SOURCES:
            p = root / relative
            if p.is_symlink() or not p.resolve().is_relative_to(root): return None
        if cert['include'] not in (root / cert['module']).read_text(encoding='utf-8'): return None
        catalogue = root.parent / 'locales/languages.json'
        if catalogue.is_symlink() or not catalogue.resolve().is_relative_to(root.parent): return None
        variants = language_variants(catalogue.read_text(encoding='utf-8'))
        return {'certificate_sha256': CERTIFICATE_SHA256, 'sources': cert['sources'], 'grammar': GRAMMAR,
                'variants': {'Preference': ['System'] + variants, 'Language': variants + ['Pseudo']}}
    except (OSError, ValueError, KeyError, TypeError, IndexError, UnicodeError, RecursionError):
        return None




def canonical_child(root, parent, name, child):
    """An include's OUT_DIR belongs to its crate, not a foreign #[path] importer."""
    root = Path(root).resolve()
    bindings = {root / 'os/src/i18n/mod.rs': (root / 'os/src/lib.rs', 'i18n'),
                root / 'machine/src/machine.rs': (root / 'machine/src/lib.rs', 'machine')}
    expected = bindings.get(Path(child).resolve())
    return expected is None or expected == (Path(parent).resolve(), name)

def declarations(root, path):
    evidence = provenance(root, path)
    if evidence is None: return ''
    if Path(path).resolve() == Path(root).resolve() / 'machine/src/machine.rs':
        from rust_test_modules import lex
        tokens = lex(Path(path).read_text(encoding='utf-8'))
        names = []
        for i in range(len(tokens) - 4):
            if tokens[i:i + 3] != [('code', 'newtype'), ('code', '!'), ('code', '(')]: continue
            j = i + 3
            while tokens[j:j + 2] == [('code', '#'), ('code', '[')]:
                # Only documentation meta is part of this reviewed invocation grammar.
                if tokens[j + 2:j + 4] != [('code', 'doc'), ('code', '=')] or tokens[j + 4][0] != 'string' or tokens[j + 5] != ('code', ']'): return ''
                j += 6
            if tokens[j][0] != 'code' or not re.fullmatch('[A-Za-z_][A-Za-z_0-9]*', tokens[j][1]) or tokens[j + 1:j + 3] != [('code', ')'), ('code', ';')]: return ''
            names.append(tokens[j][1])
        return '\n'.join('#[derive(Clone, Copy)] pub struct ' + name + '(pub u32);' for name in names)
    return '\n'.join('#[derive(Clone, Copy)] pub enum ' + name + ' { ' + ', '.join(variants) + ' }'
                     for name, variants in evidence['variants'].items())
