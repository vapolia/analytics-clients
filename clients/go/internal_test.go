package analytics

import "github.com/vapolia/analytics-clients/clients/go/internal/sender"

// The names analytics_test.go reads the shared internals under.
type wireBatch = sender.Batch

var cleanScalars = sender.Scalars
