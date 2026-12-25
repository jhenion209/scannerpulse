import { mount } from 'svelte';
import './lib/theme.css';
import App from './App.svelte';
import { loadAppsMenu } from './lib/appsMenu';

mount(App, { target: document.getElementById('app')! });
loadAppsMenu();
