package control

import "time"

// MS is a pointer to a number of milliseconds, for PassOptions.
func MS(value int64) *int64 { return &value }

// Wait is a pointer to a duration, for PassOptions.
func Wait(value time.Duration) *time.Duration { return &value }
