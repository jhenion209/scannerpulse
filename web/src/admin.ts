import { mount } from 'svelte';
import './lib/theme.css';
import './lib/admin/admin.css';
import Admin from './Admin.svelte';
import { loadAppsMenu } from './lib/appsMenu';

mount(Admin, { target: document.getElementById('app')! });
loadAppsMenu();
