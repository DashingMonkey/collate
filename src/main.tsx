import './bridge';
import React from 'react';
import ReactDOM from 'react-dom/client';
import { revealTauriWindow } from './bridge';
import i18n from './i18n';
import { ensureInteractionTracker } from './motion';
import App from './App';
import './styles.css';
import './workbench.css';
import './themes/pixel-lemon.css';

ensureInteractionTracker();

class Boundary extends React.Component<{ children: React.ReactNode }, { error: string }> {
  state = { error: '' };
  static getDerivedStateFromError(error: Error) {
    return { error: error.message };
  }
  render() {
    return this.state.error ? (
      <div className="fatal">
        <h1>{i18n.t('common:fatal.title')}</h1>
        <p>{this.state.error}</p>
        <p>{i18n.t('common:fatal.hint')}</p>
        <button onClick={() => location.reload()}>{i18n.t('common:fatal.reload')}</button>
      </div>
    ) : (
      this.props.children
    );
  }
}
function WindowReveal({ children }: { children: React.ReactNode }) {
  React.useLayoutEffect(() => {
    void revealTauriWindow();
  }, []);
  return <>{children}</>;
}

ReactDOM.createRoot(document.getElementById('root')!).render(
  <WindowReveal>
    <Boundary>
      <App />
    </Boundary>
  </WindowReveal>,
);
