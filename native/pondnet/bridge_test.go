package pondnet

import (
	"net/http"
	"testing"
	"time"
)

// A phone away from home keeps an idle connection for 5 minutes and sends its next GET on it
// without checking, so the bridge must not have closed it by then.
func TestBridgeKeepsIdleConnectionsLongerThanAPhoneDoes(t *testing.T) {
	const phonePool = 5 * time.Minute
	if idle := bridgeServer(http.NotFoundHandler()).IdleTimeout; idle <= phonePool {
		t.Fatalf("the bridge closes idle connections after %s, before the phone's %s", idle, phonePool)
	}
}
