package server

import (
	"strings"
	"testing"
)

func TestSnapshotNote(t *testing.T) {
	e := newEnv(t)
	a, b, game, _ := pair(e)
	v1 := a.base.(string)
	url := "/snapshots/" + v1 + "/note"
	if r := a.do("GET", "/snapshots/"+v1, nil).want(200); r.get("note") != "" {
		t.Fatalf("default note: %s", r.raw)
	}
	if r := b.do("PUT", url, obj{"note": "  打王前\n第二章  "}).want(200); r.str("note") != "打王前\n第二章" {
		t.Fatalf("%s", r.raw)
	}
	a.do("PUT", url, obj{"note": strings.Repeat("字", 501)}).want(400, "validation_error")
	a.do("PUT", url, obj{"note": "a\x00b"}).want(400)
	// 漏填與 null 不可當成清空
	a.do("PUT", url, obj{}).want(400)
	a.do("PUT", url, obj{"note": nil}).want(400)
	a.do("PUT", url, obj{"note": strings.Repeat("字", 500)}).want(200)

	list := a.do("GET", "/games/"+game+"/snapshots", nil).want(200).get("snapshots").([]any)
	if note := list[0].(obj)["note"]; note != strings.Repeat("字", 500) {
		t.Fatalf("note in history = %v", note)
	}
	// 發布產生的是新版本，不沿用來源的備註
	a.sync(game, map[string]files{"save": {"f": "v2"}}).want(200)
	r := a.do("POST", "/snapshots/"+v1+"/publish", obj{"expectedLatestSnapshotId": a.base}).want(200)
	if r.get("note") != "" {
		t.Fatalf("%s", r.raw)
	}
	a.do("PUT", url, obj{"note": ""}).want(200)
	if r := a.do("GET", "/snapshots/"+v1, nil).want(200); r.get("note") != "" {
		t.Fatalf("note not cleared: %s", r.raw)
	}

	a.base = r.str("id")
	pending := a.begin(game, map[string]files{"save": {"f": "v3"}})
	a.do("PUT", "/snapshots/"+pending+"/note", obj{"note": "x"}).want(409, "snapshot_not_completed")
}
