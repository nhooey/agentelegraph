//go:build notsnet

package tailnet

// Available reports whether embedded tsnet support is compiled into this binary.
func Available() bool {
	return false
}

func newPlatformProvider(_ resolvedProviderOptions) (TailnetProvider, error) {
	return nil, ErrTsnetDisabled
}
