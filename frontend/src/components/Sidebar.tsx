import { BrandMark } from './Brand';
import { Moon, Smartphone, Sun } from 'lucide-react';
import type {
  HealthResponse,
  NavTab,
  SSEConnectionState,
  ThemeMode,
} from '../types';

interface SidebarProps {
  activeTab: NavTab;
  onSelectTab: (tab: NavTab) => void;
  activeJobsCount: number;
  downloadableCount: number;
  theme: ThemeMode;
  onToggleTheme: () => void;
  health: HealthResponse | null;
  sseState: SSEConnectionState;
  onOpenSafariGuide: () => void;
}

export function Sidebar({
  activeTab,
  onSelectTab,
  activeJobsCount,
  downloadableCount,
  theme,
  onToggleTheme,
  health,
  sseState,
  onOpenSafariGuide,
}: SidebarProps) {
  const isOnline = health?.status === 'ok';
  const sseLabel =
    sseState === 'live'
      ? 'SSE поток активен'
      : sseState === 'reconnecting'
      ? 'Переподключение SSE...'
      : sseState === 'offline'
      ? 'Устройство офлайн'
      : sseState === 'fallback'
      ? 'Резервный опрос'
      : 'Подключение SSE...';

  const tabs: [NavTab, string, number?][] = [
    ['home', 'Медиа'],
    ['active', 'Задачи', activeJobsCount],
    ['completed', 'История', downloadableCount],
    ['settings', 'Настройки'],
  ];

  return (
    <aside className="sidebar" aria-label="Основная навигация">
      <div className="brand-identity">
        <BrandMark size={34} />
        <span className="brand-title">Untitled Media</span>
      </div>

      <div className="signal-status-row" title={health ? `v${health.version}` : undefined}>
        <span className="signal-dot-wrap">
          <span className={`signal-dot ${isOnline ? '' : 'offline'}`} />
          <span>{isOnline ? (sseState === 'live' ? 'на связи' : sseLabel) : 'нет связи'}</span>
        </span>
      </div>

      <nav>
        <ul className="nav-list">
          {tabs.map(([id, label, count]) => (
            <li key={id}>
              <button
                type="button"
                className={`nav-button ${activeTab === id ? 'active' : ''}`}
                aria-current={activeTab === id ? 'page' : undefined}
                onClick={() => onSelectTab(id)}
              >
                <span>{label}</span>
                {count ? <span className="nav-count">{count}</span> : null}
              </button>
            </li>
          ))}
        </ul>
      </nav>

      <button type="button" className="icon-round" onClick={onOpenSafariGuide} aria-label="Установка на iPhone">
        <Smartphone size={18} strokeWidth={1.5} />
      </button>
      <button type="button" className="icon-round" onClick={onToggleTheme} aria-label={theme === 'dark' ? 'Светлая тема' : 'Тёмная тема'}>
        {theme === 'dark' ? <Sun size={18} strokeWidth={1.5} /> : <Moon size={18} strokeWidth={1.5} />}
      </button>
    </aside>
  );
}
