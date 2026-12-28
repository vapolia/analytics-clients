package desktop_test

import (
	"context"
	"time"

	"github.com/vapolia/analytics-clients/clients/go/desktop"
)

func Example() {
	client, err := desktop.New(desktop.Options{
		IngestionUrl: "https://analytics.example.com/<sourceName>",
		AppId:        "com.example.myapp",
		IsDebugBuild: true, // from the build configuration
	})
	if err != nil {
		return // a nil client drops everything
	}
	defer func() {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()
		_ = client.Close(ctx)
	}()

	if client.IsFirstRun() {
		client.Track("first_open", nil)
	}
	client.Track("app_open", nil)

	// The welcome popup, while the question is unanswered. Its buttons call SetOptedOut.
	if client.ConsentAnswer() == nil {
		asksConsent := client.RequiresPriorConsent()
		_ = asksConsent
	}
}
