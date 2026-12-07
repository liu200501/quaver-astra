package appui

import (
	"testing"

	"github.com/Team-Quaver/quaver-astra/internal/backend"
	"github.com/Team-Quaver/quaver-astra/internal/conf"
)

func TestNavItemsForSource(t *testing.T) {
	qq := navItemsFor(backend.SourceQQ)
	soda := navItemsFor(backend.SourceSoda)
	if len(qq) == 0 || len(soda) == 0 {
		t.Fatal("两套导航都不能为空")
	}
	if len(soda) >= len(qq) {
		t.Fatal("汽水框架阶段导航应比 QQ 精简")
	}
	// 汽水导航不应出现 QQ 独占项。
	for _, it := range soda {
		if isQQOnlyRoute(it.path) {
			t.Fatalf("汽水导航含 QQ 独占项 %q", it.path)
		}
	}
	// 汽水源必须保留搜索入口（当前唯一可用的真实功能）。
	found := false
	for _, it := range soda {
		if it.path == "/search" {
			found = true
		}
	}
	if !found {
		t.Fatal("汽水导航缺少搜索入口")
	}
}

func TestBaseForSource(t *testing.T) {
	store := conf.Open(t.TempDir())
	const qqBase = "http://127.0.0.1:53000"

	if got := baseForSource(store, qqBase, backend.SourceQQ); got != qqBase {
		t.Fatalf("切回 QQ 应还原内嵌后端 %q，得到 %q", qqBase, got)
	}
	want := "http://127.0.0.1:53001"
	if got := baseForSource(store, qqBase, backend.SourceSoda); got != want {
		t.Fatalf("切到汽水应按 QQ 端口 +1 得到 %q，得到 %q", want, got)
	}
	// 显式覆盖优先。
	store.Set(backend.SodaBaseConfigKey, "http://127.0.0.1:18081/")
	if got := baseForSource(store, qqBase, backend.SourceSoda); got != "http://127.0.0.1:18081" {
		t.Fatalf("显式 SodaBase 应优先，得到 %q", got)
	}
}

func TestQQOnlyRoutes(t *testing.T) {
	for _, p := range []string{"/cloud", "/guess", "/daily", "/login/qq-quick"} {
		if !isQQOnlyRoute(p) {
			t.Fatalf("%q 应判为 QQ 独占", p)
		}
	}
	for _, p := range []string{"/", "/search", "/liked", "/playlists"} {
		if isQQOnlyRoute(p) {
			t.Fatalf("%q 不应判为 QQ 独占", p)
		}
	}
}
