# Licence data for a runtime closure, from nixpkgs metadata: walks the roots'
# host inputs (buildInputs, propagatedBuildInputs) transitively and writes one
# line per output store name: <name>[-<output>]<TAB><SPDX or short name>.
# The paid-bundle check (packaging/scripts/third-party-licences.py) reads it
# with --licence-map to give each closure member and wrapper entry its
# licence; a member with no line here and no `allow` entry fails a paid
# artefact (deny by default).
{ lib, writeText }:
name: roots:
let
  inputsOf = d: lib.filter lib.isDerivation (lib.flatten [
    (d.buildInputs or [ ]) (d.propagatedBuildInputs or [ ])
    (d.depsHostHostPropagated or [ ]) (d.depsTargetTargetPropagated or [ ])
  ]);
  keyOf = d: d.drvPath or d.outPath;
  walk = builtins.genericClosure {
    startSet = map (d: { key = keyOf d; inherit d; }) roots;
    operator = item: map (d: { key = keyOf d; inherit d; }) (inputsOf item.d);
  };
  licenceOf = d:
    let l = d.meta.license or null;
        ls = if builtins.isList l then l else if l == null then [ ] else [ l ];
        one = x: if builtins.isString x then x else x.spdxId or x.shortName or "";
    in lib.concatMapStringsSep " AND " one ls;
  linesOf = d: map (o: "${if o == "out" then d.name else "${d.name}-${o}"}\t${licenceOf d}\n")
    (d.outputs or [ "out" ]);
in
writeText "${name}-licence-map.tsv" (lib.concatStrings (lib.unique (lib.concatMap (i: linesOf i.d) walk)))
