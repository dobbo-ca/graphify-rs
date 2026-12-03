// The Go values of the four Rust tests ignored as "graphify-rs-ihc.18 follow-up"
// (graphify-rs-ihc.43). CI copies this file into graphify-go 35fcd9e
// internal/extract and runs it (.github/workflows/oracle-probe.yml). Each case
// is the test's exact inputs through FileFromBytes then Resolve, printed as JSON.
package extract

import (
	"encoding/json"
	"fmt"
	"testing"
)

type probeFile struct{ rel, src string }

func probe(t *testing.T, name string, files []probeFile) {
	var results []Result
	var rels []string
	for _, f := range files {
		results = append(results, FileFromBytes(f.rel, []byte(f.src)))
		rels = append(rels, f.rel)
	}
	b, err := json.MarshalIndent(Resolve(results, rels), "", " ")
	if err != nil {
		t.Fatal(err)
	}
	fmt.Printf("=== PROBE %s\n%s\n", name, b)
}

func TestIhc43Probe(t *testing.T) {
	probe(t, "js_type_only::test_export_type_reexport_is_stamped", []probeFile{
		{"v1.ts", "export type RouterType = { v: number };\n"},
		{"types.ts", "export type { RouterType } from \"./v1.js\";\n"},
	})
	probe(t, "python_type_only::test_python_imports_under_type_checking_are_stamped", []probeFile{
		{"pkg/__init__.py", ""},
		{"pkg/models.py", "class Item: ...\n"},
		{"pkg/service.py", "import sys\n" +
			"import typing\n" +
			"from typing import TYPE_CHECKING\n" +
			"\n" +
			"if TYPE_CHECKING:\n" +
			"    from pkg.models import Item\n" +
			"    import pkg.models\n" +
			"    from .models import Item as Rel\n" +
			"    if sys.version_info >= (3, 11):\n" +
			"        from pkg.models import Item as Nested\n" +
			"if typing.TYPE_CHECKING:\n" +
			"    from pkg.models import Item as Attr\n"},
	})
	probe(t, "python_type_only::test_python_imports_that_run_are_not_stamped", []probeFile{
		{"models.py", "class Item: ...\n"},
		{"fallback.py", "class Item: ...\n"},
		{"service.py", "from typing import TYPE_CHECKING\n" +
			"import models\n" +
			"if TYPE_CHECKING:\n" +
			"    from models import Item\n" +
			"else:\n" +
			"    from fallback import Item\n" +
			"if not TYPE_CHECKING:\n" +
			"    from models import Item as Late\n"},
	})
	for _, source := range []string{
		`"hashicorp/consul/aws"`,
		`"git::https://example.com/module.git//sub?ref=v1"`,
		`"https://example.com/module.zip"`,
		`"../missing"`,
		`"../${var.name}"`,
		`var.source`,
		`"../app" + "suffix"`,
	} {
		probe(t, "upstream_terraform_modules::test_unresolved_sources_do_not_create_topology source="+source, []probeFile{
			{"env/main.tf", "module \"app\" { source = " + source + " }\n"},
			{"app/main.tf", "resource \"aws_s3_bucket\" \"data\" {}\n"},
		})
	}
}
